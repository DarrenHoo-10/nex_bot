// @vitest-environment happy-dom
import { act, createElement, Profiler } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { State } from "./api";
import type { TodoItem } from "../../shared/personal-todos";

const fixture = vi.hoisted(() => ({ api: vi.fn(), desktop: undefined as { platform?: string; minimize?: ReturnType<typeof vi.fn> } | undefined }));
vi.mock("./api", async (original) => ({ ...await original<typeof import("./api")>(), api: fixture.api, get desktop() { return fixture.desktop; } }));
vi.mock("./auth", () => ({ useAccount: () => ({ status: {}, logout: vi.fn() }), AccountControls: () => null, AccountDeletion: () => null }));
vi.mock("../../shared/html-preview", async (original) => {
  const actual = await original<typeof import("../../shared/html-preview")>();
  return { ...actual, htmlPreviewParts: vi.fn(actual.htmlPreviewParts) };
});
import { htmlPreviewParts } from "../../shared/html-preview";
import { AgentDesktop } from "./AgentDesktop";
import { device as cliDevice, session as cliSession } from "./cli-agents/fixtures";
import { TodoWorkspace } from "./todo/TodoWorkspace";
import { PRIVACY_CHANGE } from "./workspace-sync";

let root: Root, container: HTMLDivElement;
const sync = { cursor: 1, privacyEpoch: 1, coreId: "fixture", bootId: "boot" };
let state: State;
const sources: FakeEventSource[] = [];
const observers: FakeResizeObserver[] = [];
class FakeEventSource {
  onerror: ((event: Event) => void) | null = null;
  onopen: ((event: Event) => void) | null = null;
  readyState = 0;
  private listeners = new Map<string, (event: Event) => void>();
  constructor(public url: string) { sources.push(this); }
  addEventListener(type: string, listener: (event: Event) => void) { this.listeners.set(type, listener); }
  close() {}
  emit(type: string, data: unknown) { this.listeners.get(type)?.(new MessageEvent(type, { data: JSON.stringify(data) })); }
}
class FakeResizeObserver {
  readonly targets: Element[] = [];
  constructor(public callback: ResizeObserverCallback) { observers.push(this); }
  observe(target: Element) { this.targets.push(target); }
  unobserve() {}
  disconnect() {}
}
beforeAll(async () => {
  await Promise.all([import("./panels"), import("./MemoryLibrary"), import("./groups"), import("./computer-preview/ComputerPreviewViewer")]);
});
beforeEach(async () => {
  sources.length = 0;
  observers.length = 0;
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("EventSource", FakeEventSource);
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  if (typeof URL.createObjectURL !== "function") URL.createObjectURL = () => "blob:preview";
  if (typeof URL.revokeObjectURL !== "function") URL.revokeObjectURL = () => {};
  state = {
    sync, bots: [{ id: "agent", name: "Fixture", instructions: "" }],
    conversations: [], approvals: [], memories: [], delegations: [], devices: [], tasks: [], onlineDevices: [],
    routines: [], occurrences: [], journal: [], dataDir: "", address: "", lanEnabled: false,
    node: { status: "", origin: "", root: "", exec: false, connected: false, unknownCalls: [] },
  };
  localStorage.clear();
  localStorage.setItem("nexbot.selectedAgent", "agent");
  fixture.api.mockReset().mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return state;
    if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
    if (route.startsWith("groups/list")) return { groups: [] };
    return {};
  });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  await act(async () => { root.render(createElement(AgentDesktop)); });
});
afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
  fixture.desktop = undefined;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function composer() { return container.querySelector<HTMLTextAreaElement>(".composer textarea")!; }
async function type(text: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(composer(), text);
    composer().dispatchEvent(new Event("input", { bubbles: true }));
  });
}
async function enter(options: KeyboardEventInit = {}) {
  const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key: "Enter", ...options });
  await act(async () => { composer().dispatchEvent(event); });
  return event;
}

it("keeps the chat mounted across a Core restart, call expiry and withdrawn messages, but not across another Core", async () => {
  vi.useFakeTimers();
  try {
    const field = composer();
    await type("未发送草稿");
    field.focus();
    const transcript = container.querySelector(".transcript");
    let rows = [{ id: "reply", seq: 1, role: "assistant", kind: "message", content: "已保存的回答", task_id: "old", stream_progress: "历史调用详情" }];
    fixture.api.mockImplementation(async (url: string) => {
      if (url.startsWith("state?")) return state;
      if (url.startsWith("agents/messages")) return { sync: state.sync, streaming: [], messages: rows, hasMore: false };
      return {};
    });
    const change = async (next: State["sync"]) => {
      state = { ...state, sync: next };
      await act(async () => { sources.at(-1)!.emit("change", next); });
    };
    const settle = () => act(async () => { await vi.advanceTimersByTimeAsync(250); });
    await change({ ...sync, bootId: "second", revision: 1 });
    expect(composer()).toBe(field);
    await settle();
    expect(container.textContent).toContain("已保存的回答");
    expect(container.querySelector(".transcript")).toBe(transcript);
    rows = [{ ...rows[0], stream_progress: "" }];
    await change({ ...state.sync, privacyEpoch: 2, revision: 2, callRetention: { since: 1, tasks: ["old"] } });
    expect(container.querySelector(".boot")).toBeNull();
    expect(container.textContent).toContain("已保存的回答");
    await settle();
    expect(composer()).toBe(field);
    expect(composer().value).toBe("未发送草稿");
    expect(document.activeElement).toBe(field);
    expect(container.querySelector(".transcript")).toBe(transcript);
    expect(fixture.api.mock.calls.filter(([url]) => url.startsWith("agents/messages")).at(-1)?.[0]).toContain("after=0");
    // A memory edit names no message: the reply stays while the window is read again.
    await change({ ...sync, bootId: "second", privacyEpoch: 3 });
    expect(container.textContent).toContain("已保存的回答");
    rows = [{ ...rows[0], content: "更新后的回答" }];
    await settle();
    expect(container.textContent).toContain("更新后的回答");
    expect(fixture.api.mock.calls.filter(([url]) => url.startsWith("agents/messages")).at(-1)?.[0]).toContain("after=0");
    // A withdrawn message leaves before the reload answers.
    rows = [];
    await change({ ...sync, bootId: "second", privacyEpoch: 4, removed: [{ epoch: 3, ids: ["other"] }, { epoch: 4, ids: ["reply"] }] });
    expect(container.textContent).not.toContain("更新后的回答");
    await settle();
    expect(container.querySelector(".boot")).toBeNull();
    expect(composer()).toBe(field);
    expect(composer().value).toBe("未发送草稿");
    await change({ ...sync, coreId: "another", bootId: "third", privacyEpoch: 5 });
    expect(composer()).not.toBe(field);
  } finally { vi.useRealTimers(); }
});

it("opens the shelf, document and verified sources on demand and keeps reading and book revisions separate", async () => {
  const fallback = fixture.api.getMockImplementation()!;
  const chapter = { id: "first", revision: "edition", title: "工程约定", saved: false, unread: false, contributors: ["伙伴"], updatedAt: 10 };
  const book = { id: "A/B", kind: "document", revision: "book", title: "新项目", cover: "tech", scope: "workspace", chapters: [chapter, { ...chapter, id: "second", title: "说明" }], updatedAt: 10 };
  const shelf = { enabled: true, composeEnabled: false, revision: "shelf", books: [book], pendingCount: 0, needsBaseline: true, remindersAvailable: true };
  const blocks = [
    { id: "heading", kind: "heading", text: "任务范围", sourceIds: [] },
    { id: "text", kind: "paragraph", text: "先看**预览**再`打包`。", sourceIds: ["one"] },
    { id: "table", kind: "table", text: "", rows: [["阶段", "步骤"], ["日常", "静态检查"]], sourceIds: [] },
  ];
  fixture.api.mockImplementation(async (route: string) => {
    if (route === "memory/library/shelf") return shelf;
    if (route === "memory/library/memories") return { enabled: true, revision: "first", projects: [], items: [] };
    if (route === "memory/library/book?bookId=A%2FB") return { ...book, chapters: [{ ...chapter, blocks, changedBlockIds: [] }],
      sourceIds: ["one"], memoryCount: 1, documentCount: 0, related: [] };
    if (route === "memory/library/sources") return { sources: [{ id: "one", chapterId: "first", title: "约定", origin: "user", updatedAt: 4, content: "发布前先预览" }] };
    return fallback(route);
  });
  const requests = () => fixture.api.mock.calls.filter(([route]) => route.startsWith("memory/library")).map(([route, body]) => [route, body]);
  const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
  expect(requests()).toEqual([]);
  await press('button[aria-label="知识库"]');
  expect(container.querySelector(".contact-sidebar")).toBeNull();
  expect(requests()).toEqual([["memory/library/shelf", undefined], ["memory/library/memories", undefined], ["memory/library/reading-state", { initialize: "shelf" }]]);
  await press('.lib-rail [aria-label="资料"]');
  expect(container.querySelector(".lib-volume strong")?.textContent).toBe("新项目");
  expect(container.querySelector('.lib-volume .felt-reader[aria-hidden="true"] .plush-body > img')?.getAttribute("src")).toBe("/companions/plush/iris.webp");
  expect(container.querySelector('.lib-reminders [data-avatar="apricot"]')).not.toBeNull();
  await press(".lib-volume");
  expect(container.querySelector(".lib-manuscript h3")?.textContent).toBe("任务范围");
  expect(container.querySelector(".lib-manuscript table")?.textContent).toContain("静态检查");
  expect(requests()).toHaveLength(4);
  await press('.lib-toolbar [aria-label="在文档中查找"]');
  const input = container.querySelector<HTMLInputElement>(".lib-find input")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "预览再打包");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  expect(container.querySelectorAll('.lib-manuscript mark[data-hit="0"]')).toHaveLength(3);
  await press('[aria-label="关闭查找"]');
  await press(".lib-cite");
  expect(requests().at(-1)).toEqual(["memory/library/sources", { bookId: "A/B", revision: "book" }]);
  expect(container.querySelector(".lib-reference")?.textContent).toContain("发布前先预览");
  expect(container.querySelector(".lib-reference")?.textContent).not.toContain("原话");
  await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
  await press(".lib-manuscript .lib-star");
  expect(requests().at(-1)).toEqual(["memory/library/reading-state", { bookId: "A/B", chapterId: "first", revision: "edition", saved: true }]);
  await press(".lib-path button");
  await press('.lib-rail [aria-label="收藏"]');
  expect(container.querySelector(".lib-result")?.textContent).toContain("工程约定");
  expect(container.querySelector(".lib-meta")?.textContent).toContain("新项目");
  expect(requests().filter(([route]) => route === "memory/library/options" || route === "memory/library")).toHaveLength(0);
});

const memoryProject = { key: "demo", kind: "project", name: "示例", count: 1, cover: "tech" };
const memory = { id: "memory:0", project: "demo", title: "偏好", conclusion: "早上", open: "", updatedAt: 4,
  scope: "restricted", assistants: [], saved: false, can: ["fix", "move", "delete"] };

it("filters the feed without opening the old browser and restores it after a detail visit", async () => {
  const fallback = fixture.api.getMockImplementation()!;
  fixture.api.mockImplementation(async (route: string) => {
    if (route === "memory/library/shelf") return { enabled: true, revision: "empty", books: [] };
    if (route === "memory/library/memories") return { enabled: false, projects: [memoryProject], revision: "feed", items: [memory] };
    if (route === "memory/library/memory?id=memory%3A0") return { ...memory, sections: [], blocks: [], origins: [{ title: "你好", at: 4 }] };
    return fallback(route);
  });
  const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
  await press('button[aria-label="知识库"]');
  expect(container.querySelector(".lib-disabled")?.textContent).toContain("自动收集已关闭");
  expect(container.querySelector(".lib-reminders")).toBeNull();
  expect(container.querySelector(".lib-result [aria-label=受限]")).not.toBeNull();
  expect(container.querySelector(".lib-content h2")?.textContent).toBe("更早");
  await press(".lib-projects button:last-child");
  expect(container.querySelector(".lib-project-title")?.textContent).toBe("示例");
  expect(container.querySelector(".lib-meta")?.textContent).not.toContain("示例");
  // The owner's own correction raises the privacy generation: the list is read again without losing its place.
  await act(async () => { window.dispatchEvent(new Event(PRIVACY_CHANGE)); });
  expect(container.querySelector(".lib-project-title")?.textContent).toBe("示例");
  await press(".lib-result-open");
  expect(container.querySelector(".lib-memory-page h1")?.textContent).toBe("偏好");
  expect(container.querySelector(".lib-origin")?.textContent).toContain("你好");
  await press(".lib-memory-page header button");
  expect(container.querySelector(".lib-projects [aria-pressed=true]")?.textContent).toContain("示例");
  await press(".lib-projects button:last-child");
  expect(container.querySelector(".lib-meta")?.textContent).toContain("示例");
  expect(fixture.api.mock.calls.some(([route]) => route === "memory/library")).toBe(false);
});

it("groups search hits across projects and documents, deduplicates memories and restores the filter", async () => {
  const fallback = fixture.api.getMockImplementation()!;
  const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
  const hit = { memoryId: memory.id, title: "旧标题", snippet: "早上开会" };
  const book = { kind: "document", title: "周报", id: "doc", updatedAt: 4, chapters: [{ id: "one" }] };
  fixture.api.mockImplementation(async (route: string) => {
    if (route === "memory/library/shelf") return { enabled: true, revision: "doc", books: [book] };
    if (route === "memory/library/memories") return { enabled: true, projects: [memoryProject], revision: "memory", items: [memory] };
    if (route === "memory/library/search") return { hits: [hit, hit, { bookId: "doc", chapterId: "one", title: "周报", snippet: "早上提交" }] };
    return fallback(route);
  });
  await press('button[aria-label="知识库"]');
  await press(".lib-projects button:last-child");
  vi.useFakeTimers();
  try {
    const search = container.querySelector<HTMLInputElement>(".lib-search input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "早上");
      search.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => { await vi.advanceTimersByTimeAsync(250); });
    expect(Array.from(container.querySelectorAll(".lib-content h2"), el => el.textContent)).toEqual(["记忆", "资料"]);
    expect(Array.from(container.querySelectorAll(".lib-row-title"), el => el.textContent)).toEqual(["偏好", "周报"]);
    expect(container.querySelectorAll(".lib-excerpt mark")).toHaveLength(2);
    await press('[aria-label="清空搜索"]');
    expect(container.querySelector(".lib-project-title")?.textContent).toBe("示例");
  } finally { vi.useRealTimers(); }
});

it("opens library settings from reminders and undoes a deletion before it is sent and flushes it on pagehide", async () => {
  const fallback = fixture.api.getMockImplementation()!;
  const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
  let items = ["周报", "偏好", "日程"].map((title, i) => ({ ...memory, id: `memory:${i}`, title, updatedAt: 4 - i }));
  fixture.api.mockImplementation(async (route: string, body?: { id: string }) => {
    if (route === "memory/library/shelf") return { enabled: true, remindersAvailable: true, revision: "one", books: [], pendingCount: 0 };
    if (route === "memory/library/reminders") return { enabled: false, bots: [], items: [] };
    if (route === "memory/summary") return { enabled: 1, version: 1, totalTokens: 12, incomplete: true };
    if (route === "memory/library/collected") return { total: items.length, items: items.map(item => ({ ...item, source: "Fixture" })) };
    if (route === "memory/library/memories") return { enabled: true, revision: String(items.length), projects: [memoryProject], items };
    if (route === "memory/library/memory?id=memory%3A1") return { ...items[1], sections: [], blocks: [], origins: [] };
    if (route === "memory/library/memory-delete") {
      items = items.filter(item => item.id !== body?.id);
      return { ok: true };
    }
    return fallback(route);
  });
  await press('button[aria-label="知识库"]');
  await press(".lib-reminders");
  expect(container.querySelector(".reminder-dialog")?.textContent).toContain("主动提醒已关闭");
  await press(".reminder-dialog .kr-btn-link");
  expect(container.querySelector(".preferences-nav [aria-current=page]")?.textContent).toBe("知识库");
  expect(container.querySelector(".settings-exit-button")?.textContent).toBe("返回知识库");
  expect(container.querySelector("[data-memory-total]")?.textContent).toBe("≥ 12");
  await press(".library-recent button:nth-of-type(2)");
  expect(container.querySelector(".lib-memory-page h1")?.textContent).toBe("偏好");
  await press(".lib-memory-page .lib-action-trigger");
  await press('.lib-action-menu [data-danger="true"]');
  expect(items).toHaveLength(3);
  expect(container.querySelectorAll(".lib-result")).toHaveLength(2);
  await press(".lib-notice button");
  expect(container.querySelectorAll(".lib-result")).toHaveLength(3);
  await press(".lib-result .lib-action-trigger");
  await press('.lib-action-menu [data-danger="true"]');
  await act(async () => { window.dispatchEvent(new Event("pagehide")); });
  expect(items).toHaveLength(2);
  expect(items.map(item => item.title)).toEqual(["偏好", "日程"]);
});

it("does not fall back to the item browser after a permission failure", async () => {
  const fallback = fixture.api.getMockImplementation()!;
  fixture.api.mockImplementation(async (route: string) => {
    if (route === "memory/library/shelf") throw Object.assign(new Error("无权查看"), { status: 403 });
    return fallback(route);
  });
  await act(async () => { container.querySelector<HTMLButtonElement>('button[aria-label="知识库"]')!.click(); });
  expect(container.querySelector('.memory-library [role="alert"]')?.textContent).toContain("无权查看");
  expect(fixture.api.mock.calls.some(([path]) => path === "memory/library")).toBe(false);
});

it("offers retry on older Core versions without exposing the legacy snapshot", async () => {
  const fallback = fixture.api.getMockImplementation()!;
  fixture.api.mockImplementation(async (route: string) => {
    if (route === "memory/library/shelf") return { enabled: true, books: [], revision: "one" };
    if (route === "memory/library/memories") throw Object.assign(new Error("服务版本过旧"), { status: 404 });
    return fallback(route);
  });
  await act(async () => { container.querySelector<HTMLButtonElement>('button[aria-label="知识库"]')!.click(); });
  expect(container.querySelector(".library-empty button")?.textContent).toBe("重试");
  expect(fixture.api.mock.calls.some(([path]) => path === "memory/library")).toBe(false);
});

it("opens the authenticated Feishu settings from a Stock management link", async () => {
  const previous = location.href;
  try {
    history.replaceState(null, "", "?settings=feishu");
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [] };
      if (route === "clients") return { sessions: [] };
      if (route === "feishu/deliveries") return { parts: [] };
      if (route.startsWith("feishu/")) return [];
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "from-stock" })); });
    expect(container.querySelector('.preferences-nav [aria-current="page"]')?.textContent).toBe("连接器");
    const panel = container.querySelector('section[aria-label="连接器"]:not([hidden])');
    expect(panel?.querySelector('section[aria-label="飞书"]')).toBeTruthy();
    expect(fixture.api.mock.calls.some(([route, body]) => route.startsWith("feishu/") && body)).toBe(false);
  } finally {
    history.replaceState(null, "", previous);
  }
});

it("previews user portraits without changing the account until saved", async () => {
  vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  state.userAvatar = { appearance: { kind: "preset", id: "cap" }, animated: false, version: 4 };
  await act(async () => { root.render(createElement(AgentDesktop, { key: "user-avatar" })); });
  const open = async () => {
    await act(async () => container.querySelector<HTMLButtonElement>(".workspace-account-avatar")!.click());
    const change = document.querySelector<HTMLButtonElement>('.acct-menu .acct-avatar-btn[aria-label="更换头像"]')!;
    await act(async () => change.click());
    const portraits = [...container.querySelectorAll(".user-avatar-picker [data-user-preset]")];
    expect(portraits).toHaveLength(6);
    expect(portraits.every(item => item.textContent === "" && item.getAttribute("aria-label"))).toBe(true);
    expect(container.querySelector(".user-avatar-picker .portrait-preview")?.textContent).toBe("");
    expect(container.querySelector(".user-series, .user-avatar-picker input[type=checkbox]")).toBeNull();
    expect(container.querySelector(".user-avatar-picker .custom-avatar-section")?.textContent).toBe("上传图片");
    expect(container.querySelector(".user-avatar-picker .portrait-motion")).not.toBeNull();
    const selected = container.querySelector<HTMLButtonElement>('[data-user-preset="cap"]')!;
    await act(async () => { selected.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })); });
    expect(container.querySelector('[data-user-preset="breeze"]')?.getAttribute("aria-checked")).toBe("true");
    await act(async () => container.querySelector<HTMLButtonElement>('[data-user-preset="breeze"]')!.click());
    expect(container.querySelector(".user-avatar-picker .portrait-preview img")?.getAttribute("src")).toContain("user-breeze.webp");
    const motion = container.querySelector<HTMLElement>(".user-avatar-picker .portrait-motion")!;
    expect(motion.style.backgroundImage).toContain("motion-breeze.webp");
    await act(async () => container.querySelector<HTMLButtonElement>(".portrait-replay")!.click());
    expect(container.querySelector(".user-avatar-picker .portrait-motion")).not.toBe(motion);
    expect(container.querySelector(".account-avatar img")?.getAttribute("src")).toContain("user-cap.webp");
  };
  await open();
  await act(async () => container.querySelector<HTMLButtonElement>('.user-avatar-picker button[aria-label="关闭弹窗"]')!.click());
  expect(fixture.api.mock.calls.some(([route]) => route === "user/avatar")).toBe(false);
  await open();
  await act(async () => container.querySelector<HTMLButtonElement>(".user-avatar-picker .portrait-footer button:last-child")!.click());
  expect(fixture.api).toHaveBeenCalledWith("user/avatar", { appearance: { kind: "preset", id: "breeze" }, version: 4 });
  expect(container.querySelector(".user-avatar-picker")).toBeNull();
});

function mockPhoneWidth() {
  const originalMatchMedia = window.matchMedia;
  window.matchMedia = ((query: string) => ({
    matches: query === "(min-width: 721px)" ? false : query === "(max-width: 720px)" || originalMatchMedia(query).matches,
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia;
  return originalMatchMedia;
}

it("publishes the phone directory before loading the selected bot's topics and unread history", async () => {
  const originalMatchMedia = mockPhoneWidth();
  const focus = vi.spyOn(document, "hasFocus").mockReturnValue(true);
  try {
    state = { ...state, bots: [{ ...state.bots[0], topic_count: 1, unread_count: 1, read_seq: 0 }] };
    fixture.api.mockClear().mockImplementation(async (route: string) => {
      if (route.startsWith("state?")) return state;
      if (route.startsWith("agents/topics")) return { topics: [] };
      if (route.startsWith("agents/messages")) return { sync, messages: [{ id: "reply", seq: 1, role: "assistant", content: "未读回复" }], streaming: [] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "phone-cold" })); });
    const contact = container.querySelector<HTMLButtonElement>('.contact-item[data-agent="agent"]')!;
    expect(contact.textContent).toContain("Fixture");
    const reads = () => fixture.api.mock.calls.map(([path]) => path.split("?")[0]).filter(path => /^agents\/(topics|messages|read)$/.test(path));
    expect(reads()).toEqual([]);
    await act(async () => { contact.click(); });
    expect(reads()).toEqual(["agents/topics", "agents/messages", "agents/read"]);
    expect(container.querySelector(".transcript")?.textContent).toContain("未读回复");
  } finally {
    focus.mockRestore();
    window.matchMedia = originalMatchMedia;
  }
});

it("restores the phone directory and its dock after opening a Bot or a search hit", async () => {
  const originalMatchMedia = mockPhoneWidth();
  const fallback = fixture.api.getMockImplementation()!;
  const hit = { id: "m1", botId: "agent", botName: "Fixture", createdAt: 123, snippet: "导航" };
  fixture.api.mockImplementation(async (route: string, ...args: unknown[]) => {
    if (route.startsWith("agents/search?")) return { sync, results: [hit], nextBefore: null };
    return fallback(route, ...args);
  });
  const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
  try {
    await act(async () => { root.render(createElement(AgentDesktop, { key: "phone-search" })); });
    const tabs = container.querySelector<HTMLElement>(".workspace-tabs-top")!;
    for (const withQuery of [false, true]) {
      await press(".contact-sidebar .phone-dir-search-btn");
      const input = container.querySelector<HTMLInputElement>(".contact-sidebar .phone-inline-search input")!;
      if (withQuery) {
        await act(async () => {
          Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "导航");
          input.dispatchEvent(new Event("input", { bubbles: true }));
        });
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 300)); });
        await press('.conversation-search-results [role="option"]');
      } else {
        await press('.contact-item[data-agent="agent"]');
      }
      expect(tabs.hidden).toBe(true);
      await press('button[aria-label="返回助手列表"]');
      expect(container.querySelector(".contact-sidebar.is-open")).toBeTruthy();
      expect(container.querySelector(".phone-inline-search")).toBeNull();
      expect(tabs.hidden).toBe(false);
      expect(tabs.querySelector('.workspace-bottom-dock [data-tab="agent"]')).toBeTruthy();
    }
  } finally {
    window.matchMedia = originalMatchMedia;
  }
});

it("keeps the phone assistant picker non-modal and closes it before Android leaves the chat", async () => {
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
  const originalMatchMedia = mockPhoneWidth();
  const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
  const trigger = ".assistant-switch-trigger";
  const menu = () => container.querySelector<HTMLElement>("main > header [popover]");
  const title = () => container.querySelector(`${trigger} strong`)?.textContent;
  try {
    fixture.desktop = { platform: "android", minimize: vi.fn() };
    state = { ...state, bots: [...state.bots, ...Array.from({ length: 6 }, (_, i) => ({ id: `bot${i}`, name: `助手${i}` }))] };
    await act(async () => { root.render(createElement(AgentDesktop, { key: "phone-assistants" })); });
    await press('.contact-item[data-agent="agent"]');
    await press(trigger);
    expect(container.querySelector("dialog[open]")).toBeNull();
    expect(container.querySelector(trigger)?.getAttribute("aria-expanded")).toBe("true");
    expect(menu()?.querySelector('[aria-current="true"]')?.textContent).toBe("Fixture");
    expect(menu()?.textContent).not.toContain("切换到 Agent");
    const input = menu()!.querySelector("input")!;
    await act(async () => {
      input.focus();
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    });
    expect(document.activeElement).toBe(menu()!.querySelector('[role="menuitemradio"]'));
    await act(async () => { document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", isComposing: true })); });
    expect(menu()).toBeTruthy();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "助手5");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(menu()?.textContent).toContain("助手5");
    expect(menu()?.textContent).not.toContain("助手4");
    expect(title()).toBe("Fixture");
    await act(async () => { window.dispatchEvent(new Event("nex-android-back")); });
    expect(menu()).toBeNull();
    expect(container.querySelector(".contact-sidebar.is-open")).toBeNull();
    await press(trigger);
    expect(menu()?.textContent).toContain("助手4");
    const other = [...menu()!.querySelectorAll("button")].find(row => row.textContent === "助手5")!;
    await act(async () => { other.click(); });
    expect(title()).toBe("助手5");
    expect(menu()).toBeNull();
    expect(container.querySelector<HTMLElement>(".workspace-tabs-top")?.hidden).toBe(true);
    await press(trigger);
    await press(trigger);
    expect(menu()).toBeNull();
    await press(trigger);
    await press('button[aria-label="返回助手列表"]');
    expect(menu()).toBeNull();
    expect(container.querySelector(".contact-sidebar.is-open")).toBeTruthy();
  } finally {
    window.matchMedia = originalMatchMedia;
  }
});

it("uses a two-level index-to-detail settings flow on narrow screens", async () => {
  const originalMatchMedia = mockPhoneWidth();
  try {
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [] };
      if (route === "clients") return { sessions: [] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "mobile-settings" })); });
    expect(container.querySelector(".workspace-tabs-top")).toBeTruthy();
    await act(async () => { container.querySelector<HTMLButtonElement>('.workspace-tabs-top [data-tab="me"]')!.click(); });
    expect(container.querySelector(".me-sheet")).toBeTruthy();
    expect(container.querySelector('[data-page="me"]')).toBeNull();
    expect(container.querySelector(".me-page")).toBeNull();
    expect(container.querySelector(".workspace-tabs-top")).toBeTruthy();
    const openSettingsBtn = [...container.querySelectorAll<HTMLButtonElement>(".me-sheet .me-menu-row")].find((el) => el.textContent?.includes("设置"))!;
    await act(async () => { openSettingsBtn.click(); });
    expect(container.querySelector(".me-sheet")).toBeNull();
    expect(container.querySelector<HTMLElement>(".workspace-tabs-top")?.hidden).toBe(true);
    expect(container.querySelector(".preferences-page")?.getAttribute("data-mobile-view")).toBe("index");
    expect(container.querySelector("main > header .contact-heading")?.textContent).toBe("设置");
    expect(container.querySelector('button[aria-label="返回设置"]')).toBeNull();

    const accountBtn = [...container.querySelectorAll<HTMLButtonElement>(".preferences-nav button")].find((el) => el.textContent === "账号与登录设备")!;
    await act(async () => { accountBtn.click(); });
    expect(container.querySelector(".preferences-page")?.getAttribute("data-mobile-view")).toBe("detail");
    expect(container.querySelector("main > header .contact-heading")?.textContent).toBe("账号与登录设备");
    const backBtn = container.querySelector<HTMLButtonElement>('button[aria-label="返回设置"]')!;
    expect(backBtn).toBeTruthy();

    await act(async () => { backBtn.click(); });
    expect(container.querySelector(".preferences-page")?.getAttribute("data-mobile-view")).toBe("index");
    expect(container.querySelector("main > header .contact-heading")?.textContent).toBe("设置");

    await act(async () => { container.querySelector<HTMLButtonElement>(".settings-exit-button")!.click(); });
    expect(container.querySelector('[data-page="agent"]')).toBeTruthy();
    expect(container.querySelector('[data-page="me"]')).toBeNull();
    expect(container.querySelector(".contact-sidebar.is-open")).toBeTruthy();
    expect(container.querySelector<HTMLElement>(".workspace-tabs-top")?.hidden).toBe(false);
  } finally {
    window.matchMedia = originalMatchMedia;
  }
});

it("opens only the bottom sheet when tapping the mobile avatar and closes it on Android back", async () => {
  const originalMatchMedia = mockPhoneWidth();
  const minimize = vi.fn();
  try {
    fixture.desktop = { platform: "android", minimize };
    await act(async () => { root.render(createElement(AgentDesktop, { key: "mobile-me-sheet" })); });
    await act(async () => { container.querySelector<HTMLButtonElement>('.workspace-tabs-top [data-tab="me"]')!.click(); });
    expect(container.querySelector(".me-sheet")).toBeTruthy();
    expect(container.querySelector('[data-page="me"]')).toBeNull();
    expect(container.querySelector(".me-page")).toBeNull();

    await act(async () => { window.dispatchEvent(new Event("nex-android-back")); });
    expect(container.querySelector(".me-sheet")).toBeNull();
    expect(container.querySelector('[data-page="agent"]')).toBeTruthy();
    expect(minimize).not.toHaveBeenCalled();
  } finally {
    window.matchMedia = originalMatchMedia;
  }
});

it("opens assistant details from its own button and switches assistants only after selection", async () => {
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
  vi.stubGlobal("innerHeight", 800);
  state = { ...state, bots: [...state.bots, { id: "second", name: "Second" }, { id: "third", name: "Third" }, { id: "fourth", name: "Fourth" }, { id: "other", name: "Other" }] };
  await act(async () => { root.render(createElement(AgentDesktop, { key: "assistant-switch" })); });
  const details = container.querySelector<HTMLButtonElement>(".assistant-inspector-toggle")!;
  const inspectorWasOpen = details.getAttribute("aria-expanded") === "true";
  await act(async () => details.click());
  expect(details.getAttribute("aria-expanded")).toBe(String(!inspectorWasOpen));
  expect(container.querySelector('main > header [aria-label="复制对话记录"], .panel-handle')).toBeNull();

  const title = () => container.querySelector<HTMLButtonElement>(".assistant-switch-trigger")!;
  await act(async () => title().click());
  const list = container.querySelector<HTMLDivElement>('[role="listbox"][aria-label="切换助手"]')!;
  const selected = () => list.querySelector("[data-centered]")?.textContent;
  const key = (value: string) => act(async () => { list.dispatchEvent(new KeyboardEvent("keydown", { key: value, bubbles: true })); });
  expect(selected()).toBe("Fixture");
  expect(list.scrollTop).toBeGreaterThan(0);
  expect(list.style.getPropertyValue("--assistant-visible-rows")).toBe("5");
  vi.stubGlobal("innerHeight", 160);
  await act(async () => window.dispatchEvent(new Event("resize")));
  expect(list.style.getPropertyValue("--assistant-visible-rows")).toBe("3");
  expect(list.querySelectorAll('[role="option"]:not([aria-hidden])')).toHaveLength(5);
  await key("ArrowUp");
  expect(selected()).toBe("Other");
  expect(title().textContent).toContain("Fixture");
  await key("ArrowDown");
  expect(selected()).toBe("Fixture");
  await key("ArrowUp");
  await key("Enter");
  expect(container.querySelector(".assistant-switch-panel")).toBeNull();
  expect(title().textContent).toContain("Other");
  expect(fixture.api.mock.calls.some(([route]) => route.startsWith("agents/messages?bot=other"))).toBe(true);
});

it("restores the selected plush avatar after a dropped connection without logging out", async () => {
  const fallback = fixture.api.getMockImplementation()!;
  const avatars = () => [...container.querySelectorAll("header .plush-avatar, .contact-item .plush-avatar, .welcome-stage .plush-avatar")];
  const reconnect = () => act(async () => { window.dispatchEvent(new Event("online")); });
  state = { ...state, bots: [{ ...state.bots[0], appearance_json: '{"kind":"plush","id":"gold"}' }] };
  await reconnect();
  expect(avatars().length).toBeGreaterThanOrEqual(3);
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) throw new TypeError("offline");
    return fallback(route);
  });
  vi.useFakeTimers();
  try {
    await act(async () => {
      sources.at(-1)!.onerror?.(new Event("error"));
      await vi.advanceTimersByTimeAsync(1000);
    });
  } finally { vi.useRealTimers(); }
  expect(avatars().length).toBeGreaterThanOrEqual(3);
  for (const avatar of avatars()) expect(avatar.getAttribute("data-state")).toBe("offline");
  fixture.api.mockImplementation(fallback);
  await reconnect();
  expect(avatars().length).toBeGreaterThanOrEqual(3);
  for (const avatar of avatars()) {
    expect(avatar.getAttribute("data-state")).toBe("idle");
    expect(avatar.getAttribute("data-avatar")).toBe("gold");
  }
});

it("guides an empty workspace to create its first Agent", async () => {
  state = { ...state, bots: [] };
  await act(async () => { root.render(createElement(AgentDesktop, { key: "no-agents" })); });
  expect(container.querySelector(".welcome h1")?.textContent).toBe("创建你的第一个助手");
  expect(container.querySelector(".sidebar-empty button")?.textContent).toBe("创建第一个助手");
  await act(async () => { container.querySelector<HTMLButtonElement>(".welcome button.primary")!.click(); });
  const dialog = container.querySelector("dialog.create-hub-dialog")!;
  expect(dialog.getAttribute("aria-label")).toBe("创建助手");
  expect([...dialog.querySelectorAll('.create-hub-dock [role="radio"]')].map(el => el.getAttribute("aria-label")))
    .toEqual(["NexBot", "NexAgent", "杏糖", "紫苏", "桃桃", "墨团", "星砂", "泡泡", "丸子"]);
  await act(async () => { dialog.querySelector<HTMLButtonElement>('.create-hub-chip[aria-label="泡泡"]')!.click(); });
  const name = dialog.querySelector<HTMLInputElement>('input[name="name"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(name, "总管");
    name.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const fallback = fixture.api.getMockImplementation()!;
  fixture.api.mockImplementation(async (route: string) => {
    if (route !== "bots") return fallback(route);
    state = { ...state, bots: [{ id: "new-agent", name: "总管", instructions: "" }] };
    return { id: "new-agent" };
  });
  await act(async () => { dialog.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
  expect(fixture.api).toHaveBeenCalledWith("bots", expect.objectContaining({ name: "总管", appearance: { kind: "plush", id: "lagoon" } }));
  expect(fixture.api.mock.calls.find(([route]) => route === "bots")?.[1]).not.toHaveProperty("main");
  expect(container.querySelector(".ds-welcome h1")?.textContent).toBe("总管");
});

it("keeps the new assistant visible through a stale directory read and a delayed first feed", async () => {
  const originalMatchMedia = mockPhoneWidth();
  try {
    let releaseFeed!: () => void;
    const waitForFeed = new Promise<void>(resolve => { releaseFeed = resolve; });
    let reads = 0;
    const fallback = fixture.api.getMockImplementation()!;
    const created = { id: "new-agent", name: "新助手", instructions: "已同步" };
    fixture.api.mockImplementation(async (route: string) => {
      if (route === "bots") return { id: created.id };
      if (route.startsWith("state?view=workspace") && route.includes("bot=new-agent")) {
        if (++reads === 1) return state;
        return { ...state, bots: [...state.bots, created] };
      }
      if (route.startsWith("agents/messages?bot=new-agent")) await waitForFeed;
      return fallback(route);
    });
    const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "create-mobile" })); });
    await press('.contact-sidebar button[aria-label="新建"]');
    const dialog = container.querySelector("dialog.create-hub-dialog")!;
    await press(".create-hub-tile.is-bot");
    expect(container.querySelector("dialog.create-hub-dialog")).toBe(dialog);
    const input = dialog.querySelector<HTMLInputElement>('input[name="name"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, created.name);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => { dialog.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    expect(reads).toBe(2);
    expect(container.querySelector("dialog.create-hub-dialog")).toBeNull();
    expect(container.querySelector(".assistant-switch-trigger strong")?.textContent).toBe(created.name);
    const welcome = container.querySelector(".ds-welcome");
    expect(welcome?.querySelector("h1")?.textContent).toBe(created.name);
    expect(container.querySelector(".history-loading")).toBeNull();
    expect(container.querySelector<HTMLElement>(".workspace-tabs-top")?.hidden).toBe(true);
    await act(async () => { releaseFeed(); });
    expect(container.querySelector(".ds-welcome")).toBe(welcome);
    expect(welcome?.querySelector("p")?.textContent).toBe(created.instructions);
    expect(fixture.api.mock.calls.filter(([route]) => route === "bots")).toHaveLength(1);
  } finally {
    window.matchMedia = originalMatchMedia;
  }
});

describe("Personal composer (Web, Electron and Android WebView)", () => {
  it("confirms photos into the current draft and only sends them with the final caption", async () => {
    const photos = {
      platform: "android",
      recentPhotos: vi.fn(async () => ({ permission: "granted", items: [{ id: "1", name: "photo.png", thumbUrl: "/thumb" }] })),
      readPhotos: vi.fn(async () => [{ name: "photo.png", mime: "image/png", base64: "iVBORw==" }]),
    };
    fixture.desktop = photos;
    state.modelStatusDefault = { ready: true };
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
      if (route === "attachments") return { id: "photo-1", name: "photo.png", mime: "image/png", size: 4 };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "photo-confirm" })); });
    const click = (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
    const sent = () => fixture.api.mock.calls.filter(([route]) => route === "agents/input");
    await type("这张图");
    await click(".composer-photo-trigger");
    await click(".photo-tray-tile");
    expect(container.querySelector(".photo-tray-confirm")?.textContent).toBe("确认 (1)");
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".photo-tray-confirm")!.click();
      await vi.waitFor(() => expect(fixture.api.mock.calls.some(([route]) => route === "attachments")).toBe(true));
    });
    expect(photos.readPhotos).toHaveBeenCalledWith(["1"], false);
    expect(container.querySelector(".photo-tray")).toBeNull();
    expect(container.querySelector(".attachment-image-preview")).not.toBeNull();
    expect(composer().value).toBe("这张图");
    expect(sent()).toHaveLength(0);
    await type("这张图里有什么？");
    await click('button[aria-label="发送消息"]');
    expect(sent()).toHaveLength(1);
    expect(sent()[0][1]).toMatchObject({ text: "这张图里有什么？", attachments: ["photo-1"] });
  });

  it("updates the selected model before Core confirms it, then rolls back a rejected choice", async () => {
    HTMLElement.prototype.showPopover ??= function () {};
    HTMLElement.prototype.hidePopover ??= function () {};
    state.config = { default_model: "fixture-a" };
    state.connections = [{
      id: "default", name: "Fixture", provider: "openai", endpoint: "http://127.0.0.1/v1", defaultModel: "fixture-a",
      enabled: true, isDefault: true, configured: true, version: 1, models: ["fixture-a", "fixture-b"], modelsVersion: 0, options: {},
    }];
    let rejectSave: (error: Error) => void;
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
      if (route === "bots/model") return new Promise((_resolve, reject) => { rejectSave = reject; });
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "model-choice-pending" })); });
    await type("下一条消息");
    const trigger = container.querySelector<HTMLButtonElement>(".composer-model-trigger")!;
    const send = container.querySelector<HTMLButtonElement>('button[aria-label="发送消息"]')!;
    await act(async () => { trigger.click(); });
    await act(async () => { container.querySelector<HTMLButtonElement>('.model-menu-row[title="fixture-b"]')!.click(); });
    expect(trigger.textContent).toContain("fixture-b");
    expect(send.disabled).toBe(true);
    expect(fixture.api).toHaveBeenCalledWith("bots/model", expect.objectContaining({ model: "fixture-b", version: 0 }));
    await act(async () => { rejectSave(new Error("模型已在其他设备更新")); });
    expect(trigger.textContent).toContain("fixture-a");
    expect(send.disabled).toBe(false);
    expect(container.querySelector(".error-banner")?.textContent).toContain("模型已在其他设备更新");
  });

  it("reuses unchanged rich history while typing, sending and syncing", async () => {
    const content = "## 已有结果\n\n| 项目 | 状态 |\n| --- | --- |\n| 设备 | 在线 |";
    const history = [{ id: "rich-history", role: "assistant", kind: "message", content, created_at: 1, seq: 1 }];
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return { ...state };
      if (route.startsWith("agents/messages")) return { sync, messages: /[?&]after=[1-9]/.test(route) ? [] : history.map(row => ({ ...row })), streaming: [], hasMore: false };
      return {};
    });
    await act(async () => { sources[0].emit("change", { ...sync, reset: true }); await new Promise(resolve => setTimeout(resolve, 200)); });
    const parses = () => vi.mocked(htmlPreviewParts).mock.calls.filter(([text]) => text === content).length;
    const before = parses(); expect(before).toBeGreaterThan(0);
    await type("补充一句"); await enter();
    await act(async () => { sources[0].emit("change", { ...sync, reset: true }); await new Promise(resolve => setTimeout(resolve, 200)); });
    expect(parses()).toBe(before);
    expect(container.textContent).toContain("已有结果");
  });

  it.each([
    { kind: "plush", id: "iris", src: "/companions/plush/iris.webp" },
    { kind: "custom", id: "bot-photo-42", src: "/api/bots/avatars/bot-photo-42" },
  ])("uses the active bot's $kind avatar while processing", async ({ kind, id, src }) => {
    state = {
      ...state,
      bots: [{ ...state.bots[0], appearance_json: JSON.stringify({ kind, id }) }],
      tasks: [{ id: "t1", bot_id: "agent", origin: "owner", status: "running" }],
    };
    await act(async () => { sources[0].emit("change", sync); await new Promise(resolve => setTimeout(resolve, 200)); });
    const row = container.querySelector(".processing-message");
    expect(row?.querySelector(".agent-glyph")?.getAttribute("data-avatar")).toBe(id);
    expect(row?.querySelector("img")?.getAttribute("src")).toBe(src);
    expect(row?.querySelector(".companion-badge")).toBeNull();
  });

  it("keeps the processing row until the finished task's reply is ready to commit", async () => {
    state = { ...state, tasks: [{ id: "t1", bot_id: "agent", origin: "owner", status: "running" }] };
    await act(async () => { sources[0].emit("change", sync); await new Promise(resolve => setTimeout(resolve, 200)); });
    expect(container.querySelector(".processing-message")).not.toBeNull();
    state = { ...state, tasks: [{ id: "t1", bot_id: "agent", origin: "owner", status: "succeeded" }] };
    let finishFeed!: (value: unknown) => void;
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return new Promise(resolve => { finishFeed = resolve; });
      return {};
    });
    await act(async () => { sources[0].emit("change", sync); await new Promise(resolve => setTimeout(resolve, 200)); });
    expect(container.querySelector(".processing-message")).not.toBeNull();
    await act(async () => { finishFeed({ sync, messages: [{ id: "answer", role: "assistant", kind: "message", content: "完整回复", created_at: 1, seq: 1 }], streaming: [], hasMore: false }); });
    expect(container.querySelector(".processing-message")).toBeNull();
    expect(container.textContent).toContain("完整回复");
  });
  it("sends a remembered approval only when Always allow is selected", async () => {
    state.approvals = [{ id: "approval", bot_id: "agent", argument_hash: "digest", tool_name: "device.exec", arguments_json: '{"action":"device.exec","deviceId":"fixture","command":"fixture"}', authorization_snapshot_json: "{}", remember_label: "执行终端命令 · Fixture device" }];
    await act(async () => { window.dispatchEvent(new Event("focus")); await new Promise((resolve) => setTimeout(resolve, 200)); });
    const buttons = [...container.querySelectorAll<HTMLButtonElement>(".approval .actions button")];
    expect(buttons.map((button) => button.textContent)).toEqual(["先聊两句", "拒绝", "始终允许", "允许一次"]);
    expect(buttons.every((button) => button.classList.contains("conversation-action"))).toBe(true);
    expect(buttons[2].title).toContain("Fixture device");
    await act(async () => { buttons[2].click(); });
    expect(fixture.api).toHaveBeenCalledWith("approvals", { id: "approval", hash: "digest", allow: true, remember: true });
  });
  it("hides Always allow when remember_disabled is true", async () => {
    state.approvals = [{ id: "approval-restricted", bot_id: "agent", argument_hash: "digest-restricted", tool_name: "web.fetch", arguments_json: '{"action":"web.fetch","url":"https://unregistered.example.test"}', authorization_snapshot_json: '{"secretOriginMismatch":true}', remember_label: "使用密钥「API」· 目标域名不一致", remember_disabled: true } as unknown as State["approvals"][number]];
    await act(async () => { window.dispatchEvent(new Event("focus")); await new Promise((resolve) => setTimeout(resolve, 200)); });
    const buttons = [...container.querySelectorAll<HTMLButtonElement>(".approval .actions button")];
    expect(buttons.map((button) => button.textContent)).toEqual(["先聊两句", "拒绝", "允许一次"]);
  });
  it("discusses a tool without a grant or skip button and focuses the existing draft", async () => {
    state.approvals = [{ id: "p", bot_id: "agent", argument_hash: "digest", tool_name: "device.exec", arguments_json: "{}", authorization_snapshot_json: "{}", remember_disabled: 1 }];
    await act(async () => { window.dispatchEvent(new Event("focus")); await new Promise(resolve => setTimeout(resolve, 200)); });
    await type("已有草稿");
    const buttons = [...container.querySelectorAll<HTMLButtonElement>(".approval .actions button")];
    expect(buttons.map(b => b.textContent)).toEqual(["先聊两句", "拒绝", "允许一次"]);
    await act(async () => { buttons[0].click(); });
    expect(fixture.api).toHaveBeenCalledWith("approvals", { id: "p", hash: "digest", allow: false, action: "discuss" });
    expect(document.activeElement).toBe(composer());
    expect(composer().value).toBe("已有草稿");
  });

  it.each(["discuss", "skip"])("settles a recommendation with %s without choosing an option", async askAction => {
    const asks = [{ id: "ask", kind: "choice", title: "选哪个", options: [{ label: "甲" }, { label: "乙" }] }];
    const history = [{ id: "reply", role: "assistant", kind: "message", content: "请选一个", created_at: 1, seq: 1, asks }];
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: /[?&]after=[1-9]/.test(route) ? [] : history, streaming: [], hasMore: false };
      return {};
    });
    await act(async () => { sources[0].emit("change", { ...sync, reset: true }); await new Promise(resolve => setTimeout(resolve, 200)); });
    const buttons = [...container.querySelectorAll<HTMLButtonElement>(".ask-choice footer button")];
    expect(buttons.map(b => b.textContent)).toEqual(["先聊两句", "跳过"]);
    await act(async () => { buttons[askAction === "discuss" ? 0 : 1].click(); });
    expect(fixture.api).toHaveBeenCalledWith("agents/input", expect.objectContaining({
      botId: "agent", askId: "ask", askAction, attachments: [], text: askAction === "discuss" ? expect.stringContaining("暂不执行") : expect.stringContaining("最佳判断"),
    }));
    expect(container.querySelector(".ask-choice [data-chosen]")).toBeNull();
    if (askAction === "discuss") expect(document.activeElement).toBe(composer());
  });

  it("opens a read-only routine and allows only confirmed shutdown or deletion", async () => {
    state.routines = [{ id: "r", bot_id: "agent", name: "例行巡检", prompt: "检查状态", schedule_kind: "interval", task_kind: "monitor", interval_ms: 300000, enabled: 1, next_due_at: 1900000000000 }];
    state.occurrences = [{ id: "occ", bot_id: "agent", name: "例行巡检", status: "skipped", reason: "已过期", scheduled_at: 1800000000000 }];
    await act(async () => { sources[0].emit("change", sync); await new Promise(resolve => setTimeout(resolve, 200)); });
    expect(container.querySelector(".routine-row")!.textContent).toContain("下次");
    expect(container.querySelector(".routine-summary")!.textContent).toContain("巡检");
    expect(container.querySelector('.routine-run, .routine-toggle, [aria-label="添加定时任务"]')).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>('.routine-summary')!.click());
    const dialog = container.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).not.toMatch(/现在执行|编辑|恢复/);
    expect(dialog.querySelector('input, select, textarea')).toBeNull();
    await act(async () => [...dialog.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === '关闭任务')!.click());
    expect(fixture.api).not.toHaveBeenCalledWith('routines/toggle', expect.anything());
    await act(async () => [...dialog.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === '确认关闭')!.click());
    expect(fixture.api).toHaveBeenCalledWith('routines/toggle', { id: 'r', version: undefined, enabled: false });
  });
  it("does not select a routine, background job or delegated child as the chat task or contact activity", async () => {
    // A delegated child has no inbox link, so Core reports no origin for it.
    state.tasks = [{ id: "routine-task", bot_id: "agent", origin: "routine", status: "running", objective: "后台巡检" }, { id: "job-task", bot_id: "agent", origin: "job", status: "running", objective: "后台整理" }, { id: "child-task", bot_id: "agent", origin: null, status: "running", objective: "委派子任务" }];
    await act(async () => { sources[0].emit("change", sync); await new Promise(resolve => setTimeout(resolve, 200)); });
    expect(container.querySelector('.composer .send[aria-label="停止任务"]')).toBeNull();
    expect(container.querySelector(".processing-message")).toBeNull();
    expect(container.querySelector('.contact-item[data-working="true"]')).toBeNull();
    state.tasks.push({ id: "chat-task", bot_id: "agent", origin: "owner", status: "running" });
    await act(async () => { sources[0].emit("change", sync); await new Promise(resolve => setTimeout(resolve, 200)); });
    await act(async () => container.querySelector<HTMLButtonElement>('.composer .send[aria-label="停止任务"]')!.click());
    expect(fixture.api).toHaveBeenCalledWith("cancel", { taskId: "chat-task" });
    expect(fixture.api).not.toHaveBeenCalledWith("cancel", { taskId: "job-task" });
    expect(fixture.api).not.toHaveBeenCalledWith("cancel", { taskId: "child-task" });
  });
  it("turns the send key into a stop key while the Agent works and the composer is empty", async () => {
    state = { ...state, connected: true, tasks: [{ id: "task-1", bot_id: "agent", origin: "owner", status: "running", objective: "fixture" }] } as State;
    await act(async () => { sources[0].emit("change", sync); await new Promise((resolve) => setTimeout(resolve, 300)); });
    const stop = container.querySelector<HTMLButtonElement>('.composer .send[aria-label="停止任务"]');
    expect(stop).not.toBeNull();
    expect(container.querySelector('.task-status')).toBeNull();
    await act(async () => { stop!.click(); });
    expect(fixture.api).toHaveBeenCalledWith("cancel", { taskId: "task-1" });
    await type("补充一句");
    expect(container.querySelector('.composer .send[aria-label="停止任务"]')).toBeNull();
    expect(container.querySelector('.composer .send[aria-label="发送消息"]')).not.toBeNull();
  });
  it("expands the real model settings in the notice and keeps the conversation and draft", async () => {
    await type("保留的草稿");
    const toggle = container.querySelector<HTMLButtonElement>(".model-chooser-notice button")!;
    await act(async () => { toggle.click(); });
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelector(".model-chooser-notice [data-provider-settings]")).not.toBeNull();
    expect(container.querySelector(".preferences-page")).toBeNull();
    expect(composer().value).toBe("保留的草稿");
    await act(async () => { toggle.click(); });
    expect(container.querySelector("[data-provider-settings]")).toBeNull();
    expect(composer().value).toBe("保留的草稿");
  });

  it("shows modelStatus banner copy per reason, disables send until ready, and clears automatically on state push", async () => {
    await type("准备发送");
    const sendButton = () => container.querySelector<HTMLButtonElement>('button[aria-label="发送消息"]')!;
    const noticeDiv = () => container.querySelector<HTMLDivElement>(".model-chooser-notice > div");
    const noticeButton = () => container.querySelector<HTMLButtonElement>(".model-chooser-notice > div > button");

    // no_provider
    state = { ...state, config: undefined, modelStatus: { agent: { ready: false, reason: "no_provider" } }, modelStatusDefault: { ready: false, reason: "no_provider" } };
    await act(async () => { sources[0].emit("change", sync); await new Promise((resolve) => setTimeout(resolve, 200)); });
    expect(noticeDiv()?.textContent).toContain("连接模型后，助手就能开始工作。");
    expect(noticeButton()?.textContent).toBe("选择模型");
    expect(sendButton().disabled).toBe(true);

    // no_key (even when legacy state.config exists)
    state = { ...state, config: { id: "default", default_model: "" }, modelStatus: { agent: { ready: false, reason: "no_key", provider: "OpenAI" } }, modelStatusDefault: { ready: false, reason: "no_key", provider: "OpenAI" } };
    await act(async () => { sources[0].emit("change", sync); await new Promise((resolve) => setTimeout(resolve, 200)); });
    expect(noticeDiv()?.textContent).toContain("「OpenAI」还没有保存 API Key。");
    expect(noticeButton()?.textContent).toBe("去填写");
    expect(sendButton().disabled).toBe(true);

    // no_model (even when legacy state.config exists) and button still opens ProviderSettings
    state = { ...state, config: { id: "default", default_model: "" }, modelStatus: { agent: { ready: false, reason: "no_model", provider: "OpenAI" } }, modelStatusDefault: { ready: false, reason: "no_model", provider: "OpenAI" } };
    await act(async () => { sources[0].emit("change", sync); await new Promise((resolve) => setTimeout(resolve, 200)); });
    expect(noticeDiv()?.textContent).toContain("还差一步：为「OpenAI」选择默认模型。");
    expect(noticeButton()?.textContent).toBe("选择模型");
    expect(sendButton().disabled).toBe(true);
    await act(async () => { noticeButton()!.click(); });
    expect(container.querySelector(".model-chooser-notice [data-provider-settings]")).not.toBeNull();

    // ready via state push hides banner automatically and enables send
    state = { ...state, config: { id: "default", default_model: "gpt-4o" }, modelStatus: { agent: { ready: true, provider: "OpenAI" } }, modelStatusDefault: { ready: true, provider: "OpenAI" } };
    await act(async () => { sources[0].emit("change", sync); await new Promise((resolve) => setTimeout(resolve, 200)); });
    expect(container.querySelector(".model-chooser-notice")).toBeNull();
    expect(sendButton().disabled).toBe(false);

    // Without any bots, falls back to modelStatusDefault
    state = { ...state, bots: [], modelStatus: {}, modelStatusDefault: { ready: false, reason: "no_model", provider: "默认供应商" } };
    await act(async () => { sources[0].emit("change", sync); await new Promise((resolve) => setTimeout(resolve, 200)); });
    expect(noticeDiv()?.textContent).toContain("还差一步：为「默认供应商」选择默认模型。");
    expect(noticeButton()?.textContent).toBe("选择模型");
  });

  it("does not submit an IME confirmation or Shift+Enter, and sends after the 150ms guard", async () => {
    vi.spyOn(Date, "now").mockReturnValue(2_000);
    await type("中文消息");
    await enter({ isComposing: true });
    await act(async () => { composer().dispatchEvent(new CompositionEvent("compositionend", { bubbles: true })); });
    vi.mocked(Date.now).mockReturnValue(2_149);
    await enter();
    expect(fixture.api.mock.calls.some(([route]) => route === "agents/input")).toBe(false);
    vi.mocked(Date.now).mockReturnValue(2_150);
    expect((await enter({ shiftKey: true })).defaultPrevented).toBe(false);
    expect(fixture.api.mock.calls.some(([route]) => route === "agents/input")).toBe(false);
    await enter();
    expect(fixture.api).toHaveBeenCalledWith("agents/input", expect.objectContaining({ text: "中文消息" }));
  });

  it("keeps history on screen when the event stream resets or drops", async () => {
    const history = [
      { id: "m1", role: "user", kind: "message", content: "更早的问题", created_at: 1, seq: 1 },
      { id: "m2", role: "assistant", kind: "message", content: "更早的回答", created_at: 2, seq: 2 },
    ];
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: history, streaming: [], hasMore: false };
      return {};
    });
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 200)); });
    expect(container.textContent).toContain("更早的问题");
    expect(container.textContent).toContain("更早的回答");
    await act(async () => {
      sources.at(-1)!.emit("change", { ...sync, reset: true });
      sources.at(-1)!.onerror?.(new Event("error"));
    });
    expect(container.querySelector(".boot")).toBeNull();
    expect(container.textContent).toContain("更早的问题");
    expect(container.textContent).toContain("更早的回答");
  });

  it("shows the outgoing message immediately and replaces it once when the server row arrives", async () => {
    const filename = "聊天记录备份_十二月报告.pdf";
    const history = [{ id: "m1", role: "user", kind: "message", content: "更早的问题", created_at: 1, seq: 1, source_key: "older" }];
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: history, streaming: [], hasMore: false };
      return {};
    });
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 200)); });
    let clientId = "";
    let releaseInput: () => void = () => {};
    fixture.api.mockImplementation((route: string, body?: { clientId?: string }) => {
      if (route.startsWith("state?view=workspace")) return Promise.resolve(state);
      if (route === "attachments") return Promise.resolve({ id: "file-1", name: filename, size: 4 });
      if (route === "preview?bot=agent&attachmentId=file-1") return Promise.resolve({ exists: true, title: filename, fileKind: "binary", canDownload: true });
      if (route === "agents/input") {
        clientId = String(body?.clientId ?? "");
        return new Promise((resolve) => { releaseInput = () => resolve({}); });
      }
      if (route.startsWith("agents/messages")) {
        const after = Number(new URLSearchParams(route.slice(route.indexOf("?"))).get("after") ?? 0);
        const sent = clientId ? [{ id: "sent", role: "user", kind: "message", content: `刚发出去\n\n[${filename}](/api/attachments/file-1)`, created_at: 3, seq: 3, source_key: `agent-input:agent:${clientId}` }] : [];
        return Promise.resolve({ sync, messages: [...history, ...sent].filter((row) => Number(row.seq) > after), streaming: [], hasMore: false });
      }
      return Promise.resolve({});
    });
    const picker = container.querySelector<HTMLInputElement>('input[aria-label="上传附件"]')!;
    Object.defineProperty(picker, "files", { value: [new File(["data"], filename)] });
    await act(async () => {
      picker.dispatchEvent(new Event("change", { bubbles: true }));
      await vi.waitFor(() => expect(fixture.api.mock.calls.some(([route]) => route === "attachments")).toBe(true));
    });
    await type("刚发出去");
    await enter();
    const transcript = () => container.querySelector(".transcript")!.textContent ?? "";
    expect(transcript()).toContain("更早的问题");
    expect(transcript().split("刚发出去").length - 1).toBe(1);
    expect(composer().value).toBe("");
    expect(container.querySelector(".boot")).toBeNull();
    const optimisticElement = container.querySelector('[data-message-id^="optimistic:"]');
    expect(optimisticElement?.querySelector(".message-file-card")?.textContent).toBe(filename);
    expect(optimisticElement?.querySelector(".message-file-card[href]")).toBeNull();
    expect(container.querySelector(".processing-caption")?.textContent).toBe("正在发送…");
    expect(container.querySelector(".task-status")).toBeNull();
    await act(async () => { releaseInput(); });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    expect(transcript()).toContain("更早的问题");
    expect(transcript().split("刚发出去").length - 1).toBe(1);
    expect(container.querySelector('[data-message-id="sent"]')).toBe(optimisticElement);
    const links = optimisticElement!.querySelectorAll<HTMLAnchorElement>("a.message-file-card[download]");
    expect(links).toHaveLength(1);
    expect(links[0].getAttribute("href")).toBe("/api/attachments/file-1");
    expect(links[0].textContent).toBe(filename);
    expect(links[0].getAttribute("aria-label")).toBe(`预览 ${filename}`);
    await act(async () => { links[0].click(); });
    expect(fixture.api.mock.calls.some(([route]) => route === "preview?bot=agent&attachmentId=file-1")).toBe(true);
    expect(container.querySelector(".chat-file-reader a[download]")?.getAttribute("href")).toBe("/api/preview/raw?bot=agent&attachmentId=file-1&download=1");
  });

  it("keeps the in-progress row when a newer sync supersedes the send reload", async () => {
    const gates: Array<(value: State) => void> = [];
    fixture.api.mockImplementation((route: string) => {
      if (route.startsWith("state?view=workspace")) return new Promise<State>((resolve) => { gates.push(resolve); });
      if (route === "agents/input") return Promise.resolve({});
      if (route.startsWith("agents/messages")) return Promise.resolve({ sync, messages: [], streaming: [], hasMore: false });
      return Promise.resolve({});
    });
    await type("你好");
    await act(async () => {
      composer().dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key: "Enter" }));
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(gates).toHaveLength(1);
    expect(container.querySelector(".processing-caption")?.textContent).toBe("正在发送…");
    await act(async () => {
      sources.at(-1)!.emit("change", sync);
      await new Promise((resolve) => setTimeout(resolve, 200));
    });
    expect(gates).toHaveLength(2);
    await act(async () => { gates[0](state); await new Promise((resolve) => setTimeout(resolve, 0)); });
    expect(container.querySelector(".processing-message")).not.toBeNull();
    expect(container.querySelector(".processing-caption")?.textContent).toBe("正在发送…");
    await act(async () => {
      gates[1]({ ...state, tasks: [{ id: "t1", bot_id: "agent", status: "running", origin: "owner" }] });
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(container.querySelector(".processing-message")).not.toBeNull();
    expect(container.querySelector(".processing-caption")?.textContent).toBe("执行中");
  });

  it("does not paint the live reply again once that text is in the transcript", async () => {
    const history = [{ id: "answer", role: "assistant", kind: "message", content: "完整回复", created_at: 2, seq: 2, task_id: "t1" }];
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return { ...state, tasks: [{ id: "t1", bot_id: "agent", status: "succeeded", origin: "owner" }] };
      if (route.startsWith("agents/messages")) return { sync, messages: history, streaming: [{ taskId: "t1", text: "完整回复" }, { taskId: "t2", text: "另一段" }], hasMore: false };
      return {};
    });
    await act(async () => { sources[0].emit("change", sync); await new Promise((resolve) => setTimeout(resolve, 200)); });
    // The live reply plays out at a reading pace (StreamingEdge); wait for the whole of it.
    await act(async () => { for (let i = 0; i < 40 && !(container.querySelector(".transcript")?.textContent ?? "").includes("另一段"); i++) await new Promise((resolve) => setTimeout(resolve, 50)); });
    const transcript = container.querySelector(".transcript")!.textContent ?? "";
    expect(transcript.split("完整回复").length - 1).toBe(1);
    expect(transcript).toContain("另一段");
    expect(transcript).toContain("正在回复…");
    expect(container.querySelector(".processing-message")).toBeNull();
  });

  it("preserves scrollback until sending, then returns to and follows the bottom", async () => {
    const el = container.querySelector<HTMLDivElement>(".transcript")!;
    let top = 0;
    let height = 400;
    Object.defineProperty(el, "clientHeight", { configurable: true, get: () => 100 });
    Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => height });
    const setTop = (value: number) => { top = Math.max(0, Math.min(value, height - 100)); };
    Object.defineProperty(el, "scrollTop", { configurable: true, get: () => top, set: setTop });
    el.scrollTo = ((options?: ScrollToOptions) => { if (typeof options?.top === "number") setTop(options.top); }) as typeof el.scrollTo;
    const follow = () => {
      const observer = [...observers].reverse().find((entry) => entry.targets.includes(el))!;
      observer.callback([], observer as unknown as ResizeObserver);
    };
    top = 300;
    await act(async () => { el.dispatchEvent(new Event("scroll")); });
    height = 700;
    await act(async () => { el.dispatchEvent(new Event("scroll")); });
    await act(async () => { follow(); });
    expect(top).toBe(600);
    await act(async () => {
      el.dispatchEvent(new WheelEvent("wheel", { bubbles: true, deltaY: -40 }));
      setTop(560);
      el.dispatchEvent(new Event("scroll"));
    });
    height = 900;
    await act(async () => { follow(); });
    expect(top).toBe(560);
    await type("在上面");
    await enter();
    expect(top).toBe(800);
    expect(container.querySelector(".scroll-pill")).toBeNull();
    height = 1000;
    await act(async () => { follow(); });
    expect(top).toBe(900);
    await act(async () => {
      el.dispatchEvent(new WheelEvent("wheel", { bubbles: true, deltaY: -40 }));
      setTop(800);
      el.dispatchEvent(new Event("scroll"));
    });
    height = 1100;
    await act(async () => { follow(); });
    expect(top).toBe(800);
    top = 1000;
    await act(async () => { el.dispatchEvent(new Event("scroll")); });
    height = 1200;
    await act(async () => { follow(); });
    expect(top).toBe(1100);
  });

  it("attaches a pasted screenshot and leaves a text paste alone", async () => {
    fixture.api.mockImplementation(async (route: string, body?: { name?: string }) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
      if (route === "attachments") return { id: "file-1", botId: "agent", name: body?.name, size: 4 };
      return {};
    });
    const png = new File([Uint8Array.from([1, 2, 3, 4])], "", { type: "" });
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", {
      value: { items: [{ kind: "file", type: "image/png", getAsFile: () => png }], files: [] },
    });
    await act(async () => { composer().dispatchEvent(paste); });
    expect(paste.defaultPrevented).toBe(true);
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)); });
    expect(fixture.api).toHaveBeenCalledWith("attachments", expect.objectContaining({ botId: "agent", name: "截图.png" }), expect.any(AbortSignal));
    // Images show as compact thumbnails inside the composer, not as file chips.
    const preview = container.querySelector<HTMLImageElement>(".composer.conversation-input .attachment-image-draft img.attachment-thumb-tile");
    expect(preview?.getAttribute("src")).toMatch(/^data:image\/png;base64,/);
    expect(preview?.alt).toBe("截图.png");
    expect(container.querySelector(".attachment-draft")).toBeNull();
    await type("保留草稿");
    const remove = container.querySelector<HTMLButtonElement>(".attachment-tile-remove");
    expect(remove?.getAttribute("aria-label")).toBe("移除 截图.png");
    expect(remove?.closest(".attachment-image-preview")).toBeNull();
    await act(async () => { remove!.click(); });
    expect(container.querySelector(".attachment-image-draft")).toBeNull();
    expect(document.querySelector(".image-lightbox")).toBeNull();
    expect(composer().value).toBe("保留草稿");
    expect(fixture.api.mock.calls.some(([route]) => route === "agents/input")).toBe(false);
    const text = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(text, "clipboardData", {
      value: { items: [{ kind: "string", type: "text/plain", getAsFile: () => null }], files: [] },
    });
    await act(async () => { composer().dispatchEvent(text); });
    expect(text.defaultPrevented).toBe(false);
    expect(fixture.api.mock.calls.filter(([route]) => route === "attachments")).toHaveLength(1);
  });

  it("shows only a pulsing gray placeholder until the upload succeeds", async () => {
    let finish!: (value: unknown) => void;
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
      if (route === "attachments") return new Promise((resolve) => { finish = resolve; });
      return {};
    });
    const png = new File([Uint8Array.from([1, 2, 3, 4])], "", { type: "" });
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", {
      value: { items: [{ kind: "file", type: "image/png", getAsFile: () => png }], files: [] },
    });
    await act(async () => { composer().dispatchEvent(paste); });
    const pending = container.querySelector(".attachment-image-draft.is-uploading");
    expect(pending).not.toBeNull();
    expect(pending?.textContent).toBe("");
    expect(container.querySelector(".attachment-tile-remove")?.getAttribute("aria-label")).toBe("取消上传 截图.png");
    expect(container.querySelector(".attachment-file-draft")).toBeNull();
    await act(async () => { for (let i = 0; i < 50 && !finish; i += 1) await new Promise((resolve) => setTimeout(resolve, 10)); finish({ id: "file-1", botId: "agent", name: "截图.png", size: 4, mime: "image/png" }); await new Promise((resolve) => setTimeout(resolve, 20)); });
    expect(container.querySelector(".attachment-image-draft.is-uploading")).toBeNull();
    expect(container.querySelector<HTMLImageElement>(".attachment-image-draft img.attachment-thumb-tile")?.getAttribute("src")).toMatch(/^data:image\/png;base64,/);
  });

  it("attaches pasted non-image files", async () => {
    fixture.api.mockImplementation(async (route: string, body?: { name?: string }) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
      if (route === "attachments") return { id: "file-pdf", botId: "agent", name: body?.name, size: 4, mime: "application/pdf" };
      return {};
    });
    const pdf = new File([Uint8Array.from([0x25, 0x50, 0x44, 0x46])], "report.pdf", { type: "application/pdf" });
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", {
      value: { items: [{ kind: "file", type: "application/pdf", getAsFile: () => pdf }], files: [pdf] },
    });
    await act(async () => { composer().dispatchEvent(paste); });
    expect(paste.defaultPrevented).toBe(true);
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)); });
    expect(fixture.api).toHaveBeenCalledWith("attachments", expect.objectContaining({ botId: "agent", name: "report.pdf" }), expect.any(AbortSignal));
    expect(container.querySelector(".attachment-file-draft")?.textContent).toContain("report.pdf");
    expect(container.querySelector(".attachment-image-draft")).toBeNull();
  });
});

describe("Background jobs in the chat (Web, Electron and Android WebView)", () => {
  const job = (overrides: Record<string, unknown> = {}) => ({ id: "job-1", botId: "agent", title: "整理下载文件夹", stage: "running", taskId: "job-task", originTaskId: "owner-task", todoId: null, todoVersion: null, todoStatus: null, progress: null, latestReport: null, createdAt: 1, endedAt: null, ...overrides });
  const report = (state: string, extra: Record<string, unknown> = {}) => ({ id: "report-msg", task_id: "job-task", role: state === "blocked" || state === "failed" ? "system" : "assistant", kind: state === "question" ? "request" : state === "ready" ? "result" : "error", content: `后台任务「整理下载文件夹」\n已整理 12 个文件${state === "question" ? "\n\n要保留截图吗？" : ""}`, source_key: "job-report:r1", job_id: "job-1", job_title: "整理下载文件夹", job_state: state, created_at: 2, seq: 2, ...extra });
  async function show(jobs: unknown[], messages: Array<{ seq: number; [key: string]: unknown }>, tasks: State["tasks"] = []) {
    // This fixture rewrites its rows in place between stages. Core would then
    // advance the privacy generation and invalidate the cached transcript.
    const generation = { ...state.sync, privacyEpoch: state.sync.privacyEpoch + 1 };
    state = { ...state, sync: generation, jobs, tasks } as State;
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) {
        const after = Number(new URLSearchParams(route.split("?")[1]).get("after") ?? 0);
        return { sync: generation, messages: messages.filter(message => message.seq > after), streaming: [], hasMore: false };
      }
      return {};
    });
    await act(async () => { sources.at(-1)!.emit("change", generation); });
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 280)); });
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  }
  const cardButtons = () => [...container.querySelectorAll<HTMLButtonElement>(".job-card .actions button, .job-card + .job-response-actions button")].map(button => button.textContent);
  const cardButton = (label: string) => [...container.querySelectorAll<HTMLButtonElement>(".job-card .actions button, .job-card + .job-response-actions button")].find(button => button.textContent === label)!;

  it("renders old routine errors as plain notices without changing quoted JSON in normal replies", async () => {
    const raw = '{"type":"error","error":{"type":"service_unavailable_error","message":"private payload"}}';
    await show([], [
      { id: "old-report", role: "system", kind: "error", content: "定时任务「示例检查」\n" + raw, source_key: "routine-report:r1", seq: 1, created_at: 1 },
      { id: "quote", role: "assistant", kind: "message", content: raw, seq: 2, created_at: 2 },
    ]);
    const notice = container.querySelector('[data-message-id="old-report"]')!;
    expect(notice.querySelector(".failure-notice strong")?.textContent).toBe("定时任务「示例检查」");
    expect(notice.querySelector(".failure-notice p")?.textContent).toBe("模型服务暂时繁忙，请稍后再试。");
    expect(notice.outerHTML).not.toMatch(/private payload|service_unavailable_error|<details/);
    expect(container.querySelector('[data-message-id="quote"]')?.textContent).toContain("private payload");
  });

  it("shows the hand-off as a marker and the report as a card whose actions follow the job's current stage", async () => {
    const latest = { id: "r1", state: "question", summary: "已整理 12 个文件", question: "要保留截图吗？", messageId: "report-msg", createdAt: 2 };
    await show([job({ stage: "question", latestReport: latest })], [
      { id: "start-msg", role: "system", kind: "activity", content: "已交给后台：整理下载文件夹", source_key: "job-start:job-1", job_id: "job-1", job_title: "整理下载文件夹", created_at: 1, seq: 1 },
      report("question"),
    ]);
    expect(container.querySelector(".job-marker")?.textContent).toContain("已交给后台");
    expect(container.querySelector(".job-card header")?.textContent).toBe("整理下载文件夹等待你回答");
    expect(container.querySelector(".job-card-body")?.textContent).toContain("要保留截图吗？");
    expect(container.querySelector(".job-card-body")?.textContent).not.toContain("后台任务「");
    expect(cardButtons()).toEqual(["回复"]);
    expect(cardButton("回复").childElementCount).toBe(0);
    expect(cardButton("回复").dataset.size).toBe("compact");
    // Blocked and running report cards do not render a stop button.
    await show([job({ stage: "blocked", latestReport: { ...latest, state: "blocked", question: null } })], [report("blocked")]);
    expect(cardButtons()).toEqual([]);
    await show([job({ stage: "running", taskId: "next-round", latestReport: latest })], [report("question")]);
    expect(cardButtons()).toEqual([]);
    await show([job({ stage: "done", endedAt: 3, latestReport: { ...latest, state: "ready", question: null } })], [report("ready")]);
    expect(cardButtons()).toEqual([]);
    // Keep actions, but never put private diagnostics into the DOM, even inside a disclosure.
    await show([job({ stage: "failed", latestReport: { ...latest, state: "failed", question: null } })], [report("failed", { content: "后台任务「整理下载文件夹」\n模型服务连接超时。请求地址：http://127.0.0.1:1/v1。错误代码 ETIMEDOUT" })]);
    expect(cardButtons()).toEqual(["重试", "查看"]);
    expect(container.querySelector(".job-card .failure-notice p")?.textContent).toBe("服务响应超时，请稍后重试");
    expect(container.querySelector(".job-card")?.outerHTML).not.toMatch(/ETIMEDOUT|127\.0\.0\.1|详细信息/);
    await show([job({ stage: "failed", latestReport: { ...latest, state: "failed", question: null } })], [report("failed", { content: '后台任务「整理下载文件夹」\n400: {"type":"rate_limit_error"}' })]);
    expect(container.querySelector(".job-card .failure-notice p")?.textContent).toBe("请求太频繁，请稍后再试。");
    expect(container.querySelector(".job-card")?.outerHTML).not.toMatch(/rate_limit_error|详细信息/);
    await act(async () => cardButton("重试").click());
    expect(fixture.api).toHaveBeenCalledWith("jobs/input", { jobId: "job-1", text: "再试一次", clientId: expect.any(String) });
    await act(async () => cardButton("查看").click());
    expect(container.querySelector(".job-chat-bar")).not.toBeNull();
    // An older report of the job carries no actions.
    await show([job({ stage: "question", latestReport: { ...latest, messageId: "newer" } })], [report("question")]);
    expect(cardButtons()).toEqual([]);
  });

  it("accepts or revises a todo's delivery from the card with the todo's version", async () => {
    const latest = { id: "r1", state: "ready", summary: "已整理 12 个文件", question: null, messageId: "report-msg", createdAt: 2 };
    await show([job({ stage: "review", todoId: "todo-1", todoVersion: 7, todoStatus: "review", latestReport: latest })], [report("ready")]);
    expect(cardButtons()).toEqual(["验收", "修改"]);
    await act(async () => cardButton("验收").click());
    expect(fixture.api).toHaveBeenCalledWith("todos/action", { id: "todo-1", version: 7, action: "complete" });
    await act(async () => cardButton("修改").click());
    const dialog = container.querySelector('[role="dialog"]')!;
    await act(async () => {
      const field = dialog.querySelector("textarea")!;
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, "加上截图");
      dialog.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(fixture.api).toHaveBeenCalledWith("todos/action", expect.objectContaining({ id: "todo-1", version: 7, action: "start", feedback: "加上截图" }));
  });

  it("replies to a job's question through jobs/input, not the main chat, and keeps the draft when refused", async () => {
    const latest = { id: "r1", state: "question", summary: "已整理 12 个文件", question: "要保留截图吗？", messageId: "report-msg", createdAt: 2 };
    await show([job({ stage: "question", latestReport: latest })], [report("question")]);
    await act(async () => cardButton("回复").click());
    expect(container.querySelector(".reply-job-bar")?.textContent).toContain("回复后台任务：整理下载文件夹");
    await type("保留"); await enter();
    expect(fixture.api).toHaveBeenCalledWith("jobs/input", expect.objectContaining({ jobId: "job-1", text: "保留", clientId: expect.any(String) }));
    expect(fixture.api.mock.calls.some(([route]) => route === "agents/input")).toBe(false);
    expect(container.querySelector(".reply-job-bar")).toBeNull();
    expect(cardButtons()).toEqual([]);
    // A saved reply hides the old controls even if the job snapshot still shows the previous round.
    const clientId = fixture.api.mock.calls.filter(([route]) => route === "jobs/input").at(-1)?.[1].clientId;
    const savedReply = { id: "reply", role: "user", job_id: "job-1", content: "保留", source_key: `job-input:job-1:${clientId}`, created_at: 3, seq: 3 };
    await show([job({ stage: "question", latestReport: latest })], [report("question"), savedReply]);
    expect(cardButtons()).toEqual([]);
    const nextReport = report("question", { id: "next-report", task_id: "next-round", created_at: 4, seq: 4 });
    await show([job({ stage: "question", taskId: "next-round", latestReport: { ...latest, messageId: nextReport.id } })], [report("question"), savedReply, nextReport]);
    expect(cardButtons()).toEqual(["回复"]);
    // A refused reply (a stopped job) restores the draft and the reply target.
    fixture.api.mockImplementation(async (route: string) => {
      if (route === "jobs/input") throw new Error("后台任务已停止，不能再补充");
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync: state.sync, messages: [], streaming: [], hasMore: false };
      return {};
    });
    await act(async () => cardButton("回复").click());
    await type("再补充"); await enter();
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 50)); });
    expect(composer().value).toBe("再补充");
    expect(container.querySelector(".reply-job-bar")).not.toBeNull();
    expect(cardButtons()).toEqual(["回复"]);
    expect(container.querySelector('main .error-banner[role="alert"]')?.textContent).toContain("已停止");
    // Cancelling the reply returns to the main chat.
    await act(async () => container.querySelector<HTMLButtonElement>('.reply-job-bar button[aria-label="取消回复"]')!.click());
    await type("主对话的问题"); await enter();
    expect(fixture.api).toHaveBeenCalledWith("agents/input", expect.objectContaining({ text: "主对话的问题" }));
  });

  it("defaults bulk archive to ended failures, preserves the selected revision and undoes the returned batch", async () => {
    await show([job({stage:"failed",canArchive:true,version:3}),
      job({id:"ask",title:"等待回答",stage:"question",canArchive:true,version:2}),
      job({id:"busy",title:"运行中",canArchive:false,version:0})], []);
    const action = (label: string) => [...container.querySelectorAll<HTMLButtonElement>(".job-panel button")].find(button => button.textContent === label)!;
    await act(async () => action("批量归档").click());
    const checks = [...container.querySelectorAll<HTMLInputElement>('.job-panel input[type="checkbox"]')];
    expect(checks.map(input => input.checked)).toEqual([true,false,false]);
    expect(checks[2].disabled).toBe(true);
    fixture.api.mockResolvedValueOnce({batchId:"batch",changed:[{id:"job-1"}],skipped:[]});
    await act(async () => action("归档所选（1）").click());
    expect(fixture.api).toHaveBeenCalledWith("jobs/archive", expect.objectContaining({
      botId:"agent", targets:[{ id:"job-1",taskId:"job-task",version:3 }],
    }));
    fixture.api.mockResolvedValueOnce({batchId:"undo",changed:[{id:"job-1"}],skipped:[]});
    await act(async () => action("撤销").click());
    expect(fixture.api).toHaveBeenCalledWith("jobs/restore", expect.objectContaining({botId:"agent",batchId:"batch"}));
    expect(fixture.api.mock.calls.some(call => call[0] === "jobs/input" || call[0] === "jobs/stop")).toBe(false);
  });

  it("lists open jobs in the right inspector panel without stop controls, opens one as its own conversation, and the stop key stops only the main chat", async () => {
    await show([job(), job({ id: "job-2", title: "导出报告", stage: "question", taskId: "job-task-2" }), job({ id: "job-3", title: "旧任务", stage: "done", endedAt: 5 })], [],
      [{ id: "owner-task", bot_id: "agent", origin: "owner", status: "running" }, { id: "job-task", bot_id: "agent", origin: "job", status: "running" }]);
    // Header stays uncluttered: no background-task pill in the chat header.
    expect(container.querySelector(".jobs-pill, .jobs-pill-anchor")).toBeNull();
    const inspector = container.querySelector(".inspector")!;
    expect([...inspector.querySelectorAll("h2")].map(h => h.textContent)).toContain("后台任务");
    expect([...inspector.querySelectorAll("h2")].map(h => h.textContent)).not.toEqual(expect.arrayContaining(["正在处理"]));
    expect(inspector.querySelector(".routine-history")).toBeNull();
    const rows = [...inspector.querySelectorAll<HTMLButtonElement>(".job-list .job-row")];
    expect(rows.map(row => row.textContent)).toEqual(["整理下载文件夹执行中", "导出报告等待你回答"]);
    expect(rows[1].querySelector("button[aria-label^='停止']")).toBeNull();
    expect([...inspector.querySelectorAll("button")].map(b => b.textContent)).not.toEqual(expect.arrayContaining(["停止", "停止全部"]));
    await act(async () => container.querySelector<HTMLButtonElement>('.composer .send[aria-label="停止任务"]')!.click());
    expect(fixture.api).toHaveBeenCalledWith("cancel", { taskId: "owner-task" });
    expect(fixture.api).not.toHaveBeenCalledWith("cancel", { taskId: "job-task" });
    await act(async () => rows[0].click());
    expect(fixture.api).toHaveBeenCalledWith("jobs/detail?id=job-1", undefined, expect.any(AbortSignal));
    expect(container.querySelector(".job-chat-bar")).not.toBeNull();
    expect(inspector.querySelector('.job-row[aria-current="true"]')?.textContent).toBe("整理下载文件夹执行中");
    expect(container.querySelector('textarea[aria-label="发送给子代理的消息"]')).not.toBeNull();
    expect(container.querySelector('textarea[aria-label="发送给助手的消息"]')).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>(".job-chat-back")!.click());
    expect([...inspector.querySelectorAll(".job-list .job-row")].map(row => row.textContent)).toEqual(["整理下载文件夹执行中", "导出报告等待你回答"]);
    expect(container.querySelector('textarea[aria-label="发送给助手的消息"]')).not.toBeNull();
    expect(container.querySelector('.contact-item[data-working="true"]')).not.toBeNull();
  });
});

it("opens an inline finance topic in the shared chat and replies to its original conversation", async () => {
  const topic = {conversationId:"finance-test-thread", title:"示例讨论", audience:"private", sourceContext:{}, last_activity_at:1, message_count:1, unread_count:0, activeTask:null};
  const message = {id:"original", seq:1, role:"user", kind:"message", content:"主题内容", conversation_id:topic.conversationId, created_at:1};
  fixture.api.mockImplementation(async (route:string) => {
    if (route.startsWith("state?view=workspace")) return { ...state, bots: [{ ...state.bots[0], chat_mode: "topics" }] };
    if (route.startsWith("agents/topics?")) return {topics:[topic]};
    if (route.startsWith("agents/tasks?")) return {tasks:[]};
    if (route.startsWith("agents/messages?")) return {messages: /[?&]after=[1-9]/.test(route) ? [] : [message], sync, streaming:[], hasMore:false};
    return {conversationId:topic.conversationId};
  });
  await act(async () => { root.render(createElement(AgentDesktop, {key:"finance-inline"})); });
  const thread = container.querySelector<HTMLButtonElement>(".transcript-inner .topic-bubble");
  expect(thread?.textContent).toContain("示例讨论");
  expect(container.querySelector(".composer-dock textarea")).toBeTruthy();
  expect(container.querySelector(".transcript")?.textContent).not.toContain("主题内容");
  await act(async () => {thread!.click();});
  expect(container.querySelector(".transcript")?.textContent).toContain("主题内容");
  await type("继续会话"); await enter();
  expect(fixture.api).toHaveBeenCalledWith("agents/input",expect.objectContaining({conversationId:topic.conversationId,text:"继续会话"}));
  await act(async () => { container.querySelector<HTMLButtonElement>(".topic-context button")!.click(); });
  await type("新的研究"); await enter();
  expect(fixture.api).toHaveBeenCalledWith("agents/input", expect.objectContaining({ botId: "agent", text: "新的研究", newConversation: true }));
  expect(fixture.api.mock.calls.some(([route]) => route === "agents/finance")).toBe(false);
});

it("reveals quote and copy for just the tapped message and dismisses them without hiding timestamps", async () => {
  const messages = [
    { id: "question", role: "user", kind: "message", content: "用户问题", created_at: 1, seq: 1 },
    { id: "first", role: "assistant", kind: "message", content: "连续回复一", created_at: 2, seq: 2 },
    { id: "last", role: "assistant", kind: "message", content: "连续回复二", created_at: 3, seq: 3 },
  ];
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return state;
    if (route.startsWith("agents/messages")) return { sync, messages, streaming: [], hasMore: false };
    return {};
  });
  await act(async () => { root.render(createElement(AgentDesktop, { key: "tap-actions" })); });
  const row = (id: string) => container.querySelector<HTMLElement>(`[data-message-id="${id}"]`)!;
  const tap = (id: string) => act(async () => { row(id).querySelector<HTMLElement>(".bubble p")!.click(); });
  const tools = () => container.querySelectorAll(".message-tools");
  expect(tools()).toHaveLength(0);
  expect(row("question").querySelector(".message-meta")).toBeNull();
  expect(row("last").querySelector("time")).not.toBeNull();
  await tap("question");
  expect(row("question").querySelector(".message-tools")?.textContent).toBe("引用复制");
  await tap("first");
  expect(tools()).toHaveLength(1);
  expect(row("first").querySelector('[title="复制内容"]')).not.toBeNull();
  await tap("first");
  expect(tools()).toHaveLength(0);
  await tap("last");
  await act(async () => { container.querySelector<HTMLElement>(".transcript")!.click(); });
  expect(tools()).toHaveLength(0);
  await tap("question");
  await act(async () => { row("question").querySelector<HTMLButtonElement>('[title="引用回复"]')!.click(); });
  expect(tools()).toHaveLength(0);
  expect(container.querySelector(".composer-dock")?.textContent).toContain("用户问题");
});

describe("Tool steps in the chat (Web, Electron and Android WebView)", () => {
  it("expands a memory-write step in place instead of opening the side panel", async () => {
    const history = [{ id: "m1", role: "assistant", kind: "message", content: "已写入长期记忆。", stream_progress: "正在记录偏好", created_at: 1, seq: 1, tool_steps: [{ id: "call1", tool_name: "memory.write", status: "succeeded", summary: "写作偏好", preview: "", created_at: 1 }] }];
    const base = fixture.api.getMockImplementation()!;
    fixture.api.mockImplementation(async (route: string, ...rest: unknown[]) => {
      if (route.startsWith("state?view=workspace")) return { ...state };
      if (route.startsWith("agents/messages")) return { sync, messages: /[?&]after=[1-9]/.test(route) ? [] : history.map(row => ({ ...row })), streaming: [], hasMore: false };
      if (route.startsWith("preview?callId=call1")) return { kind: "tool", id: "call1", title: "memory.write", status: "succeeded", arguments: JSON.stringify({ title: "写作偏好", content: "报告用中文写，先给结论再给依据。" }), content: JSON.stringify({ saved: true, version: 2 }, null, 2) };
      return base(route, ...rest);
    });
    await act(async () => { sources[0].emit("change", { ...sync, reset: true }); await new Promise(resolve => setTimeout(resolve, 200)); });
    const more = container.querySelector<HTMLButtonElement>(".message-progress > button")!;
    expect(more.textContent).toBe("更多内容");
    expect(container.textContent).not.toContain("正在记录偏好");
    await act(async () => { more.click(); });
    expect(more.parentElement?.textContent).toContain("正在记录偏好");
    expect(more.parentElement?.querySelector('[title="复制内容"]')).toBeNull();
    const row = container.querySelector<HTMLButtonElement>(".step-list .step-row");
    expect(row?.textContent).toContain("写入长期记忆");
    expect(container.querySelector('[data-right="closed"]')).not.toBeNull();
    await act(async () => { row!.click(); });
    expect(container.querySelector(".message-tools")).toBeNull();
    const detail = container.querySelector(".step-list .step-detail");
    expect(detail?.textContent).toContain("写入内容");
    expect(detail?.textContent).toContain("报告用中文写，先给结论再给依据。");
    expect(detail?.textContent).not.toContain("saved");
    expect(fixture.api.mock.calls.some(([route]) => String(route).startsWith("preview?callId=call1"))).toBe(true);
    expect(container.querySelector(".preview-card")).toBeNull();
    expect(container.querySelector('[data-right="closed"]')).not.toBeNull();
    await act(async () => { container.querySelector<HTMLButtonElement>(".step-list .step-row")!.click(); });
    expect(container.querySelector(".step-list .step-detail")).toBeNull();
  });
});

it("streams text without refetching and keeps cached history when another workspace resource changes", async () => {
  const versioned = { ...sync, revision: 2, at: 2000 };
  const history = [{ id: "saved", role: "assistant", kind: "message", content: "历史消息", created_at: 1200, seq: 8 }];
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return { ...state, historySeq: 8, sync: versioned };
    if (route.startsWith("agents/messages")) return { sync: versioned, messages: history, streaming: [], hasMore: false };
    return {};
  });
  await act(async () => {
    sources.at(-1)!.emit("change", versioned);
    await new Promise(resolve => setTimeout(resolve, 240));
  });
  const first = fixture.api.mock.calls.filter(([route]) => route.startsWith("agents/messages")).at(-1)?.[0] as string;
  expect(first).toContain("view=window");
  expect(first).toMatch(/[?&]at=\d+/);
  expect(first).toMatch(/[?&](before|after)=\d+/);
  fixture.api.mockClear();
  await act(async () => {
    sources.at(-1)!.emit("delta", { taskId: "streaming-1", offset: 0, text: "新" });
    sources.at(-1)!.emit("delta", { taskId: "streaming-1", offset: 1, text: "回复" });
    sources.at(-1)!.emit("change", versioned);
    await new Promise(resolve => setTimeout(resolve, 240));
  });
  expect(fixture.api.mock.calls.some(([route]) => route.startsWith("state?") || route.startsWith("agents/messages"))).toBe(false);
  await act(async () => {
    sources.at(-1)!.emit("change", { ...versioned, cursor: 2, revision: 3 });
    await new Promise(resolve => setTimeout(resolve, 240));
  });
  expect(fixture.api.mock.calls.some(([route]) => route.startsWith("state?"))).toBe(true);
  expect(fixture.api.mock.calls.some(([route]) => route.startsWith("agents/messages"))).toBe(false);
});

it("loads the first workspace snapshot when the desktop document starts hidden", async () => {
  vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  await act(async () => { root.unmount(); });
  fixture.api.mockClear();
  root = createRoot(container);
  await act(async () => { root.render(createElement(AgentDesktop)); });
  expect(fixture.api.mock.calls.some(([route]) => route.startsWith("state?view=workspace"))).toBe(true);
  expect(container.querySelector(".workspace-brand")).not.toBeNull();
});

it("shows existing topics for a non-finance assistant with topic_count > 0, marks topic reads, and keeps main chat continuous", async () => {
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  const topic = { conversationId: "forked-thread", title: "分支排查", audience: "private", sourceContext: {}, last_activity_at: 2, message_count: 2, unread_count: 1, activeTask: null };
  const topicMessage = { id: "tm-1", seq: 12, role: "assistant", kind: "message", content: "话题结论", conversation_id: topic.conversationId, created_at: 2 };
  const mainMessage = { id: "mm-1", seq: 5, role: "assistant", kind: "message", content: "主对话结论", created_at: 1 };
  const withTopics: State = { ...state, bots: [{ id: "agent", name: "开发专家", instructions: "", topic_count: 1, topic_unread_count: 1, unread_count: 1 }] };
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return withTopics;
    if (route.startsWith("agents/topics?")) return { topics: [topic] };
    if (route.startsWith("agents/messages?")) {
      if (route.includes("conversationId=forked-thread")) return { messages: /[?&]after=[1-9]/.test(route) ? [] : [topicMessage], sync, streaming: [], hasMore: false };
      return { messages: /[?&]after=[1-9]/.test(route) ? [] : [mainMessage], sync, streaming: [], hasMore: false };
    }
    return {};
  });
  fixture.api.mockClear();
  await act(async () => { root.render(createElement(AgentDesktop, { key: "non-finance-topics" })); });
  const bubble = container.querySelector<HTMLButtonElement>(".transcript-inner .topic-bubble");
  expect(fixture.api.mock.calls.some(([route]) => route === "agents/finance")).toBe(false);
  expect(bubble?.textContent).toContain("分支排查");
  expect(bubble?.textContent).toContain("1 未读");
  await type("主对话追问"); await enter();
  const mainCall = fixture.api.mock.calls.find(([route]) => route === "agents/input")?.[1] as Record<string, unknown> | undefined;
  expect(mainCall?.text).toBe("主对话追问");
  expect(mainCall?.newConversation).toBeUndefined();
  expect(mainCall?.conversationId).toBeUndefined();
  await act(async () => { bubble!.click(); });
  expect(fixture.api).toHaveBeenCalledWith("agents/read", { botId: "agent", seq: 12, conversationId: topic.conversationId });
});

it("keeps a connected workspace on foreground and refetches on revision advance or SSE reconnect", async () => {
  const version = { ...sync, revision: 1 };
  state = { ...state, sync: version };
  await act(async () => { root.render(createElement(AgentDesktop, { key: "warm-workspace" })); });
  const events = sources.at(-1)!;
  events.readyState = 1;
  await act(async () => { events.onopen?.(new Event("open")); events.emit("change", version); });
  fixture.api.mockClear();
  await act(async () => {
    document.dispatchEvent(new Event("visibilitychange"));
    events.emit("change", version);
    await new Promise((resolve) => setTimeout(resolve, 220));
  });
  expect(fixture.api.mock.calls.some(([route]) => route.startsWith("state?view=workspace"))).toBe(false);
  expect(container.querySelector(".boot")).toBeNull();

  state = { ...state, sync: { ...version, revision: 2 } };
  await act(async () => {
    events.emit("change", state.sync);
    await new Promise((resolve) => setTimeout(resolve, 220));
  });
  expect(fixture.api.mock.calls.filter(([route]) => route.startsWith("state?view=workspace"))).toHaveLength(1);

  // A second open is a reconnect, even when the next event repeats the last revision.
  fixture.api.mockClear();
  await act(async () => {
    events.onopen?.(new Event("open"));
    events.emit("change", state.sync);
    await new Promise((resolve) => setTimeout(resolve, 220));
  });
  expect(fixture.api.mock.calls.filter(([route]) => route.startsWith("state?view=workspace"))).toHaveLength(1);
});

it("marks loaded messages read as soon as the window regains focus", async () => {
  let focused = false;
  vi.spyOn(document, "hasFocus").mockImplementation(() => focused);
  const message = { id: "m-focus", seq: 9, role: "assistant", kind: "message", content: "已到达的消息", created_at: 100 };
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return { ...state, historySeq: 9 };
    if (route.startsWith("agents/messages?")) return { messages: /[?&]after=[1-9]/.test(route) ? [] : [message], sync, streaming: [], hasMore: false };
    return {};
  });
  fixture.api.mockClear();
  await act(async () => { root.render(createElement(AgentDesktop, { key: "focus-read" })); });
  expect(fixture.api.mock.calls.some(([route]) => route === "agents/read")).toBe(false);
  focused = true;
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(fixture.api).toHaveBeenCalledWith("agents/read", { botId: "agent", seq: 9, conversationId: undefined });
});

it("opens a notification on the current bot at the latest reply without waiting for state before starting the feed", async () => {
  fixture.desktop = { platform: "android" };
  await act(async () => { root.render(createElement(AgentDesktop, { key: "android-notification" })); });
  await type("未发送的文字");
  const scroller = container.querySelector<HTMLDivElement>(".transcript")!;
  let top = 60;
  Object.defineProperties(scroller, {
    clientHeight: { configurable: true, value: 400 },
    scrollHeight: { configurable: true, value: 1600 },
    scrollTop: { configurable: true, get: () => top, set: (value: number) => { top = value; } },
  });
  const nextSync = { ...sync, cursor: 41 };
  const next = { ...state, sync: nextSync, historySeq: 41, bots: [{ ...state.bots[0], unread_count: 41, read_seq: 0 }] };
  let resolveState!: (snapshot: State) => void;
  const waiting = new Promise<State>(resolve => { resolveState = resolve; });
  const reads: string[] = [];
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return waiting;
    if (route.startsWith("agents/messages?")) {
      reads.push(route);
      return { sync: nextSync, messages: [40, 41].map(seq => ({
        id: "r" + seq, role: "assistant", kind: "message", content: "新回复 " + seq, seq, created_at: seq,
      })), hasOlder: true, hasMore: false, streaming: [] };
    }
    return {};
  });
  await act(async () => { window.dispatchEvent(new CustomEvent("nex-android-agent", { detail: "agent" })); });
  expect(reads).toHaveLength(1);
  expect(reads[0]).toContain("before=" + Number.MAX_SAFE_INTEGER);
  expect(container.textContent).not.toContain("新回复 41");
  await act(async () => { resolveState(next); });
  expect(reads).toHaveLength(1);
  expect(container.textContent).toContain("新回复 41");
  expect(container.querySelector("[data-unread-target=true]")).toBeNull();
  expect(top).toBe(1200);
  expect(composer().value).toBe("未发送的文字");
});

it("rechecks the notification tail when the state read covers a newer privacy generation", async () => {
  fixture.desktop = { platform: "android" };
  await act(async () => { root.render(createElement(AgentDesktop, { key: "android-privacy-notification" })); });
  const newer = { ...sync, cursor: 42, privacyEpoch: sync.privacyEpoch + 1 };
  let reads = 0;
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return { ...state, sync: newer, historySeq: 42 };
    if (route.startsWith("agents/messages?")) {
      const first = ++reads === 1;
      return { sync: first ? sync : newer, messages: [{
        id: "r42", seq: 42, role: "assistant", kind: "message", content: first ? "已撤回的内容" : "有效回复", created_at: 42,
      }], hasMore: false, streaming: [] };
    }
    return {};
  });
  await act(async () => { window.dispatchEvent(new CustomEvent("nex-android-agent", { detail: "agent" })); });
  expect(reads).toBe(2);
  expect(container.textContent).toContain("有效回复");
  expect(container.textContent).not.toContain("已撤回的内容");
});

it("jumps to the earliest unread message or unread topic card on open, and offers back-to-bottom when scrolled far up", async () => {
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  const scrolled: Element[] = [];
  const origScrollIntoView = Element.prototype.scrollIntoView;
  Element.prototype.scrollIntoView = function () { scrolled.push(this); };
  try {
    const unreadTopic = {
      conversationId: "topic-unread",
      title: "更新卡住排查",
      audience: "private",
      sourceContext: { channel: "feishu", chatType: "p2p" },
      last_activity_at: 300,
      message_count: 3,
      messages: [{ id: "tm-2", role: "assistant", content: "查到了。**NexBot macOS** 已定位" }],
      read_seq: 10,
      unread_count: 2,
      activeTask: null,
    };
    const topicMessages = [
      { id: "tm-0", seq: 10, role: "assistant", kind: "message", content: "旧回复", conversation_id: "topic-unread", created_at: 100 },
      { id: "tm-1", seq: 11, role: "assistant", kind: "message", content: "最早未读话题回复", conversation_id: "topic-unread", created_at: 200 },
      { id: "tm-2", seq: 12, role: "assistant", kind: "message", content: "最新话题回复", conversation_id: "topic-unread", created_at: 300 },
    ];
    const mainMessages = [
      { id: "mm-1", seq: 1, role: "assistant", kind: "message", content: "历史消息", created_at: 100 },
      { id: "mm-2", seq: 2, role: "assistant", kind: "message", content: "主对话已读", created_at: 400 },
    ];
    const topicBotState: State = {
      ...state,
      bots: [{ id: "agent", name: "开发专家", instructions: "", read_seq: 2, topic_count: 1, topic_unread_count: 2, unread_count: 2 }],
    };
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return topicBotState;
      if (route.startsWith("agents/topics?")) return { topics: [unreadTopic] };
      if (route.startsWith("agents/messages?")) {
        if (route.includes("conversationId=topic-unread")) return { messages: /[?&]after=[1-9]/.test(route) ? [] : topicMessages, sync, streaming: [], hasMore: false };
        return { messages: /[?&]after=[1-9]/.test(route) ? [] : mainMessages, sync, streaming: [], hasMore: false };
      }
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "unread-topic-jump" })); });

    const topicTarget = container.querySelector<HTMLElement>('[data-unread-target="true"] [data-topic-id="topic-unread"]');
    expect(topicTarget).toBeTruthy();
    expect(topicTarget?.textContent).toContain("查到了。NexBot macOS 已定位");
    expect(topicTarget?.textContent).not.toContain("**");
    expect(scrolled.some((el) => el.getAttribute("data-unread-target") === "true" && el.querySelector('[data-topic-id="topic-unread"]'))).toBe(true);

    // Entering the unread sub-conversation jumps to its earliest unread message (tm-1) with an unread divider.
    scrolled.length = 0;
    await act(async () => { topicTarget!.querySelector<HTMLButtonElement>(".topic-bubble")!.click(); });
    const unreadMsgRow = container.querySelector<HTMLElement>('[data-unread-target="true"]');
    expect(unreadMsgRow?.querySelector('[data-message-id="tm-1"]')).toBeTruthy();
    expect(unreadMsgRow?.querySelector(".unread-divider")?.textContent).toBe("以下为未读消息");
    expect(scrolled).toContain(unreadMsgRow);

    // Scrolling far up (> 480px) shows the floating "回到底部" capsule even with only 3 messages; clicking it returns to bottom.
    const scroller = container.querySelector<HTMLDivElement>(".transcript")!;
    let scrollTop = 200;
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 400 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => 1200 });
    Object.defineProperty(scroller, "scrollTop", { configurable: true, get: () => scrollTop, set: (value: number) => { scrollTop = value; } });
    scroller.scrollTo = ((options?: ScrollToOptions) => { if (options && typeof options.top === "number") scrollTop = options.top; }) as typeof scroller.scrollTo;
    await act(async () => {
      scroller.dispatchEvent(new WheelEvent("wheel", { bubbles: true, deltaY: -80 }));
      scroller.dispatchEvent(new Event("scroll"));
    });
    const pill = container.querySelector<HTMLButtonElement>(".scroll-pill");
    expect(pill).toBeTruthy();
    expect(pill?.textContent).toContain("回到底部");
    await act(async () => { pill!.click(); });
    expect(scrollTop).toBe(1200);
    expect(container.querySelector(".scroll-pill")).toBeNull();
  } finally {
    Element.prototype.scrollIntoView = origScrollIntoView;
  }
});

it("keeps external group chats out of the main transcript and opens them silently from the right inspector", async () => {
  const topics = [
    {
      conversationId: "group-feedback",
      title: "键盘收回去的bug还没修复",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_feedback", chatName: "nex_bot问题反馈群", inline: true },
      last_activity_at: 400,
      message_count: 22,
      unread_count: 0,
      activeTask: null,
    },
    {
      conversationId: "group-product-t1",
      title: "iOS 侧边栏动效",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_product", chatName: "产品需求讨论群" },
      last_activity_at: 350,
      message_count: 6,
      unread_count: 0,
      activeTask: null,
    },
    {
      conversationId: "group-product-t2",
      title: "审批策略梳理",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_product", chatName: "产品需求讨论群" },
      last_activity_at: 300,
      message_count: 4,
      unread_count: 0,
      activeTask: null,
    },
  ];
  const groupBotState: State = {
    ...state,
    bots: [
      { id: "agent", name: "开发专家", instructions: "", read_seq: 1, last_message: "私聊最新回复", topic_count: 3, topic_unread_count: 0, unread_count: 0 },
      { id: "peer", name: "个人助理", instructions: "", read_seq: 0, topic_count: 0, topic_unread_count: 0, unread_count: 0 },
    ],
    tasks: [
      { id: "t-group-run", bot_id: "agent", conversation_id: "group-feedback", root_conversation_id: "group-feedback", origin: "owner", status: "running", objective: "处理群反馈", computer_device_id: "dev-mac", computer_device_name: "Mac Studio", external_group: 1 },
      { id: "t-group-peer", bot_id: "peer", conversation_id: "child-peer-conv", root_conversation_id: "group-feedback", origin: "delegated", status: "awaiting_approval", objective: "子任务排查", external_group: 1 },
    ],
    delegations: [
      { id: "d-group-peer", parent_task_id: "t-group-run", child_task_id: "t-group-peer", sender_bot_id: "agent", receiver_bot_id: "peer" },
    ],
    devices: [
      { id: "dev-mac", name: "Mac Studio", platform: "macos" },
    ],
    approvals: [
      { id: "ap-group", bot_id: "agent", root_bot_id: "agent", conversation_id: "group-feedback", root_conversation_id: "group-feedback", task_id: "t-group-run", tool_name: "skill.delete", argument_hash: "h1", arguments_json: "{}", external_group: 1 },
      { id: "ap-group-peer", bot_id: "peer", root_bot_id: "agent", conversation_id: "child-peer-conv", root_conversation_id: "group-feedback", task_id: "t-group-peer", tool_name: "skill.delete", argument_hash: "h-peer", arguments_json: "{}", external_group: 1 },
    ],
    jobs: [
      {
        id: "job-from-group", botId: "agent", title: "群聊后台排查", stage: "running", taskId: "t-jg",
        originTaskId: null, todoId: null, todoVersion: null, todoStatus: null, progress: null,
        latestReport: null, createdAt: 400, endedAt: null, externalGroup: true,
      },
    ],
  };
  let resolvePeerState: (() => void) | undefined;
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) {
      if (route.includes("bot=peer")) {
        await new Promise<void>((resolve) => { resolvePeerState = resolve; });
      }
      return groupBotState;
    }
    if (route.startsWith("agents/topics?")) {
      const params = new URLSearchParams(route.split("?")[1] ?? "");
      if (params.get("bot") !== "agent") return { topics: [] };
      const singleId = params.get("conversationId");
      return { topics: singleId ? topics.filter((item) => item.conversationId === singleId) : topics };
    }
    if (route.startsWith("agents/messages?")) {
      if (route.includes("conversationId=group-feedback")) {
        return { messages: [{ id: "gf-1", seq: 1, role: "assistant", kind: "message", content: "群内回复", conversation_id: "group-feedback", created_at: 400 }], sync, streaming: [], hasMore: false };
      }
      if (route.includes("conversationId=group-product-t1")) {
        return { messages: [{ id: "gp-1", seq: 1, role: "assistant", kind: "message", content: "话题 1 回复", conversation_id: "group-product-t1", created_at: 350 }], sync, streaming: [], hasMore: false };
      }
      if (route.includes("conversationId=group-product-t2")) {
        return { messages: [{ id: "gp-2", seq: 1, role: "assistant", kind: "message", content: "话题 2 回复", conversation_id: "group-product-t2", created_at: 300 }], sync, streaming: [], hasMore: false };
      }
      return { messages: [{ id: "mm-1", seq: 1, role: "assistant", kind: "message", content: "主对话保持干净", created_at: 100 }], sync, streaming: [], hasMore: false };
    }
    return {};
  });
  await act(async () => { root.render(createElement(AgentDesktop, { key: "external-group-inspector" })); });

  // Main chat shows only the private message, zero external group bubbles/approvals/computer preview, and keeps contact preview silent.
  expect(container.querySelectorAll(".transcript-inner .topic-bubble")).toHaveLength(0);
  expect(container.querySelectorAll(".approval")).toHaveLength(0);
  expect(container.querySelectorAll(".task-status")).toHaveLength(0);
  expect(container.querySelector(".cpv-entry")).toBeNull();
  const agentRow = container.querySelector<HTMLButtonElement>('button.contact-item[data-agent="agent"]');
  expect(agentRow?.textContent).toContain("私聊最新回复");
  expect(agentRow?.textContent).not.toContain("群聊后台排查");
  const toggle = container.querySelector<HTMLButtonElement>(".assistant-inspector-toggle");
  expect(toggle?.getAttribute("data-jobs")).toBeNull();
  if (toggle?.getAttribute("aria-expanded") !== "true") {
    await act(async () => { toggle!.click(); });
  }

  // Right inspector groups the 3 external topics into 2 group entries without unread badges.
  const groupRows = container.querySelectorAll<HTMLButtonElement>(".group-chat-row");
  expect(groupRows).toHaveLength(2);
  expect(groupRows[0].textContent).toContain("nex_bot问题反馈群");
  expect(groupRows[0].textContent).toContain("飞书 · 22 条消息");
  expect(groupRows[1].textContent).toContain("产品需求讨论群");
  expect(groupRows[1].textContent).toContain("飞书 · 2 个话题");
  expect(container.querySelector(".group-chats-section")?.textContent).not.toContain("未读");

  // Clicking single-conversation normal group opens it directly, shows BOTH root and cross-bot delegated approvals with actual executing Bot labels, zero dead-end waiting-peer links, and the group's computer preview.
  await act(async () => { groupRows[0].click(); });
  expect(container.querySelector(".topic-context strong")?.textContent).toBe("nex_bot问题反馈群");
  expect(container.querySelector(".topic-context small")?.textContent).toBe("回复到飞书群");
  expect(container.querySelector(".group-topic-switcher")).toBeNull();
  expect(container.querySelector(".cpv-entry-subtitle")?.textContent).toBe("处理群反馈");
  const groupApprovals = container.querySelectorAll<HTMLElement>(".approval");
  expect(groupApprovals).toHaveLength(2);
  expect(groupApprovals[0].querySelector("strong")?.textContent).toContain("开发专家 需要你的批准");
  expect(groupApprovals[1].querySelector("strong")?.textContent).toContain("个人助理 需要你的批准");
  expect(container.querySelectorAll(".task-status")).toHaveLength(0);
  await act(async () => { groupApprovals[1].querySelector<HTMLButtonElement>('[data-decision="once"]')!.click(); });
  expect(fixture.api).toHaveBeenCalledWith("approvals", { id: "ap-group-peer", hash: "h-peer", allow: true });
  expect(container.querySelectorAll(".group-chat-row")).toHaveLength(2);

  // Clicking multi-topic group expands its subtopics; clicking a subtopic opens it with sibling pills and hides unrelated group approvals.
  await act(async () => { container.querySelectorAll<HTMLButtonElement>(".group-chat-row")[1].click(); });
  const subtopics = container.querySelectorAll<HTMLButtonElement>(".group-chat-subtopic");
  expect(subtopics).toHaveLength(2);
  await act(async () => { subtopics[0].click(); });
  expect(container.querySelector(".topic-context strong")?.textContent).toBe("iOS 侧边栏动效");
  expect(container.querySelector(".topic-context small")?.textContent).toBe("回复到飞书话题 · 产品需求讨论群");
  expect(container.querySelectorAll(".approval")).toHaveLength(0);
  expect(container.querySelectorAll(".group-chat-row")).toHaveLength(2);
  const pills = container.querySelectorAll<HTMLButtonElement>(".group-topic-pill");
  expect(pills).toHaveLength(2);
  await act(async () => { pills[1].click(); });
  expect(container.querySelector(".topic-context strong")?.textContent).toBe("审批策略梳理");
  expect(container.querySelectorAll(".group-topic-pill")).toHaveLength(2);
  expect(fixture.api.mock.calls.some(([route]) => typeof route === "string" && route.startsWith("agents/topics?") && route.includes("conversationId="))).toBe(false);

  // Switching to another Bot immediately isolates the group directory BEFORE the new Bot's state response resolves.
  const peerButton = container.querySelector<HTMLButtonElement>('button.contact-item[data-agent="peer"]');
  expect(peerButton).toBeTruthy();
  await act(async () => { peerButton!.click(); });
  expect(container.querySelectorAll(".group-chat-row")).toHaveLength(0);
  await act(async () => { resolvePeerState?.(); });
  expect(container.querySelectorAll(".group-chat-row")).toHaveLength(0);
});

it("does not show an edit button for pending queued topic messages and keeps retry clientId scoped per topic", async () => {
  const topics = [
    {
      conversationId: "group-t1",
      title: "话题 A",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_edit", chatName: "编辑测试群" },
      last_activity_at: 400,
      message_count: 2,
      unread_count: 0,
      activeTask: null,
    },
    {
      conversationId: "group-t2",
      title: "话题 B",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_edit", chatName: "编辑测试群" },
      last_activity_at: 300,
      message_count: 1,
      unread_count: 0,
      activeTask: null,
    },
  ];
  const editState: State = {
    ...state,
    config: { id: "default", default_model: "gpt-4o" },
    modelStatus: { agent: { ready: true, provider: "OpenAI" } },
    bots: [{ id: "agent", name: "开发专家", instructions: "", read_seq: 1, topic_count: 2, topic_unread_count: 0, unread_count: 0 }],
  };
  let inputAttempt = 0;
  const inputBodies: Array<{ conversationId?: string; clientId?: string; text?: string }> = [];
  fixture.api.mockImplementation(async (route: string, body?: Record<string, unknown>) => {
    if (route.startsWith("state?view=workspace")) return editState;
    if (route.startsWith("agents/topics?")) return { topics };
    if (route.startsWith("agents/messages?")) {
      if (route.includes("conversationId=group-t1")) {
        return {
          messages: [
            { id: "q-1", seq: 1, role: "user", kind: "message", content: "原排队内容", input_status: "pending", conversation_id: "group-t1", created_at: 400 },
          ],
          sync, streaming: [], hasMore: false,
        };
      }
      if (route.includes("conversationId=group-t2")) {
        return {
          messages: [{ id: "m-2", seq: 1, role: "assistant", kind: "message", content: "话题 B 内容", conversation_id: "group-t2", created_at: 300 }],
          sync, streaming: [], hasMore: false,
        };
      }
      return { messages: [], sync, streaming: [], hasMore: false };
    }
    if (route === "agents/input") {
      const payload = body as { conversationId?: string; clientId?: string; text?: string };
      inputBodies.push(payload);
      if (payload.conversationId === "group-t1") {
        inputAttempt++;
        if (inputAttempt === 1) throw Object.assign(new Error("服务响应超时"), { status: 408 });
      }
      return { conversationId: payload.conversationId };
    }
    return {};
  });

  await act(async () => { root.render(createElement(AgentDesktop, { key: "topic-edit-retry" })); });
  const toggle = container.querySelector<HTMLButtonElement>(".assistant-inspector-toggle");
  if (toggle?.getAttribute("aria-expanded") !== "true") {
    await act(async () => { toggle!.click(); });
  }
  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });
  await act(async () => { container.querySelectorAll<HTMLButtonElement>(".group-chat-subtopic")[0].click(); });

  // Pending queued messages must not render an edit button.
  expect([...container.querySelectorAll<HTMLButtonElement>("button")].some((btn) => btn.textContent === "编辑排队消息")).toBe(false);
  expect(container.querySelector(".quote-bar")).toBeNull();

  // Hit HTTP 408 timeout in topic A, send in sibling topic B, then retry topic A with the same clientId.
  await type("补充内容");
  await enter();
  expect(inputBodies).toHaveLength(1);
  expect(composer().value).toBe("补充内容");

  await act(async () => { container.querySelectorAll<HTMLButtonElement>(".group-topic-pill")[1].click(); });
  await type("话题B消息");
  await enter();

  await act(async () => { container.querySelectorAll<HTMLButtonElement>(".group-topic-pill")[0].click(); });
  expect(composer().value).toBe("补充内容");
  await enter();
  expect(inputBodies).toHaveLength(3);
  expect(inputBodies[2].conversationId).toBe("group-t1");
  expect(inputBodies[2].clientId).toBe(inputBodies[0].clientId);
});

it("keeps group job reply failures scoped to the group conversation without leaking into the main chat draft", async () => {
  const topics = [
    {
      conversationId: "group-job",
      title: "群聊任务讨论",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_job", chatName: "群聊任务测试群", inline: true },
      last_activity_at: 400,
      message_count: 1,
      unread_count: 0,
      activeTask: null,
    },
  ];
  const jobState: State = {
    ...state,
    config: { id: "default", default_model: "gpt-4o" },
    modelStatus: { agent: { ready: true, provider: "OpenAI" } },
    bots: [{ id: "agent", name: "开发专家", instructions: "", read_seq: 1, topic_count: 1, topic_unread_count: 0, unread_count: 0 }],
    jobs: [
      {
        id: "job-q", botId: "agent", title: "群聊排查任务", stage: "question", taskId: "t-job-q",
        originTaskId: null, todoId: null, todoVersion: null, todoStatus: null, progress: null,
        latestReport: { id: "rep-1", state: "question", summary: "请确认群内参数", question: "请确认群内参数", messageId: "m-job-q", createdAt: 400 },
        createdAt: 400, endedAt: null, externalGroup: true,
      },
    ],
  };
  let rejectJobInput: ((reason?: unknown) => void) | undefined;
  const postedRoutes: Array<[string, unknown]> = [];
  fixture.api.mockImplementation(async (route: string, body?: unknown) => {
    if (route.startsWith("state?view=workspace")) return jobState;
    if (route.startsWith("agents/topics?")) return { topics };
    if (route.startsWith("agents/messages?")) {
      if (route.includes("conversationId=group-job")) {
        return {
          messages: [
            {
              id: "m-job-q", seq: 1, role: "assistant", kind: "message",
              content: "后台任务「群聊排查任务」\n请确认群内参数",
              task_id: "t-job-q", job_id: "job-q", job_title: "群聊排查任务", job_state: "question",
              conversation_id: "group-job", created_at: 400,
            },
          ],
          sync, streaming: [], hasMore: false,
        };
      }
      return { messages: [{ id: "m-priv", seq: 1, role: "assistant", kind: "message", content: "主聊内容", created_at: 100 }], sync, streaming: [], hasMore: false };
    }
    if (route === "jobs/input") {
      postedRoutes.push([route, body]);
      return await new Promise<never>((_resolve, reject) => { rejectJobInput = reject; });
    }
    if (route === "agents/input") {
      postedRoutes.push([route, body]);
      return { ok: true };
    }
    return {};
  });

  await act(async () => { root.render(createElement(AgentDesktop, { key: "group-job-reply-isolation" })); });
  // Save a private main-chat draft before entering the external group.
  await type("私聊未发送草稿");
  expect(composer().value).toBe("私聊未发送草稿");

  const toggle = container.querySelector<HTMLButtonElement>(".assistant-inspector-toggle");
  if (toggle?.getAttribute("aria-expanded") !== "true") {
    await act(async () => { toggle!.click(); });
  }
  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });
  expect(composer().value).toBe("");

  // Start replying to the group's job question card and submit while keeping jobs/input pending.
  await act(async () => { container.querySelector<HTMLButtonElement>(".job-response-actions button")!.click(); });
  expect(container.querySelector(".reply-job-bar")?.textContent).toContain("群聊排查任务");
  await type("群任务回答");
  await enter();
  expect(postedRoutes).toHaveLength(1);
  expect(postedRoutes[0][0]).toBe("jobs/input");
  expect(composer().value).toBe("");
  expect(container.querySelector(".reply-job-bar")).toBeNull();

  // Return to main chat BEFORE jobs/input rejects: main draft must remain untouched and never inherit the failed group job reply.
  await act(async () => { container.querySelector<HTMLButtonElement>(".topic-context button")!.click(); });
  expect(composer().value).toBe("私聊未发送草稿");
  expect(container.querySelector(".reply-job-bar")).toBeNull();

  await act(async () => { rejectJobInput?.(new Error("网络中断")); });
  expect(composer().value).toBe("私聊未发送草稿");
  expect(container.querySelector(".reply-job-bar")).toBeNull();

  // Submitting in main chat must send to agents/input, never jobs/input.
  await enter();
  expect(postedRoutes).toHaveLength(2);
  expect(postedRoutes[1][0]).toBe("agents/input");
  expect(postedRoutes[1][1]).toEqual(expect.objectContaining({ botId: "agent", text: "私聊未发送草稿" }));

  // Re-opening the group conversation restores its failed reply text and replyJob target in-place.
  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });
  expect(composer().value).toBe("群任务回答");
  expect(container.querySelector(".reply-job-bar")?.textContent).toContain("群聊排查任务");
});

it("does not reattach a failed job reply target to a newer draft or edit, and restores card-only job replies with the same clientId", async () => {
  const topics = [
    {
      conversationId: "group-job-rev",
      title: "群聊任务讨论",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_job_rev", chatName: "群聊草稿版本群", inline: true },
      last_activity_at: 400,
      message_count: 2,
      unread_count: 0,
      activeTask: null,
    },
  ];
  const jobState: State = {
    ...state,
    config: { id: "default", default_model: "gpt-4o" },
    modelStatus: { agent: { ready: true, provider: "OpenAI" } },
    bots: [{ id: "agent", name: "开发专家", instructions: "", read_seq: 1, topic_count: 1, topic_unread_count: 0, unread_count: 0 }],
    jobs: [
      {
        id: "job-rev", botId: "agent", title: "群聊排查任务", stage: "question", taskId: "t-job-rev",
        originTaskId: null, todoId: null, todoVersion: null, todoStatus: null, progress: null,
        latestReport: { id: "rep-rev", state: "question", summary: "请确认群内参数", question: "请确认群内参数", messageId: "m-job-rev", createdAt: 400 },
        createdAt: 400, endedAt: null, externalGroup: true,
      },
    ],
  };
  let rejectJobInput: ((reason?: unknown) => void) | undefined;
  let jobInputAttempt = 0;
  const calls: Array<{ route: string; body: Record<string, unknown> }> = [];
  fixture.api.mockImplementation(async (route: string, body?: Record<string, unknown>) => {
    if (route.startsWith("state?view=workspace")) return jobState;
    if (route.startsWith("agents/topics?")) return { topics };
    if (route.startsWith("agents/messages?")) {
      if (route.includes("conversationId=group-job-rev")) {
        return {
          messages: [
            {
              id: "m-job-rev", seq: 1, role: "assistant", kind: "message",
              content: "后台任务「群聊排查任务」\n请确认群内参数",
              task_id: "t-job-rev", job_id: "job-rev", job_title: "群聊排查任务", job_state: "question",
              conversation_id: "group-job-rev", created_at: 400,
            },
            {
              id: "q-pending-1", seq: 2, role: "user", kind: "message",
              content: "原排队消息", input_status: "pending",
              conversation_id: "group-job-rev", created_at: 410,
            },
          ],
          sync, streaming: [], hasMore: false,
        };
      }
      return { messages: [], sync, streaming: [], hasMore: false };
    }
    if (route === "jobs/input") {
      jobInputAttempt++;
      calls.push({ route, body: body ?? {} });
      if (jobInputAttempt <= 2) {
        return await new Promise<never>((_resolve, reject) => { rejectJobInput = reject; });
      }
      return { ok: true };
    }
    if (route === "agents/input") {
      calls.push({ route, body: body ?? {} });
      return { conversationId: "group-job-rev" };
    }
    return {};
  });

  await act(async () => { root.render(createElement(AgentDesktop, { key: "group-job-draft-revision" })); });
  const toggle = container.querySelector<HTMLButtonElement>(".assistant-inspector-toggle");
  if (toggle?.getAttribute("aria-expanded") !== "true") {
    await act(async () => { toggle!.click(); });
  }
  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });

  // Case 1: Submit job reply A, then before jobs/input rejects, type normal message B and return to main chat.
  // Rejection must NOT attach job A onto message B; returning to the group and submitting B must go to agents/input.
  await act(async () => { container.querySelector<HTMLButtonElement>(".job-response-actions button")!.click(); });
  await type("旧任务回答 A");
  await enter();
  expect(calls).toHaveLength(1);
  expect(calls[0].route).toBe("jobs/input");
  await type("新普通消息 B");
  await act(async () => { container.querySelector<HTMLButtonElement>(".topic-context button")!.click(); });
  await act(async () => { rejectJobInput?.(new Error("超时")); });
  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });
  expect(composer().value).toBe("新普通消息 B");
  expect(container.querySelector(".reply-job-bar")).toBeNull();
  await enter();
  expect(calls).toHaveLength(2);
  expect(calls[1].route).toBe("agents/input");
  expect(calls[1].body).toEqual(expect.objectContaining({ text: "新普通消息 B", conversationId: "group-job-rev" }));

  // Pending queued topic messages must not expose an edit button.
  expect([...container.querySelectorAll<HTMLButtonElement>("button")].some((btn) => btn.textContent === "编辑排队消息")).toBe(false);

  // Case 2: Card-only (>200 chars) job reply fails after returning to main chat; re-opening group restores the paste card & replyJob,
  // and retrying sends the exact full pasted text with the SAME clientId.
  const longText = "群聊长文本排查日志".repeat(30);
  await act(async () => { container.querySelector<HTMLButtonElement>(".job-response-actions button")!.click(); });
  const paste = new Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(paste, "clipboardData", {
    value: { items: [], files: [], getData: (kind: string) => (kind === "text/plain" ? longText : "") },
  });
  await act(async () => { composer().dispatchEvent(paste); });
  expect(paste.defaultPrevented).toBe(true);
  expect(container.querySelectorAll('[data-testid="paste-text-card"]')).toHaveLength(1);
  expect(composer().value).toBe("");
  await enter();
  expect(calls).toHaveLength(3);
  expect(calls[2].route).toBe("jobs/input");
  expect(calls[2].body.text).toBe(longText);
  expect(container.querySelectorAll('[data-testid="paste-text-card"]')).toHaveLength(0);
  await act(async () => { container.querySelector<HTMLButtonElement>(".topic-context button")!.click(); });
  await act(async () => { rejectJobInput?.(new Error("连接中断")); });

  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });
  expect(container.querySelectorAll('[data-testid="paste-text-card"]')).toHaveLength(1);
  expect(container.querySelector(".reply-job-bar")?.textContent).toContain("群聊排查任务");
  await enter();
  expect(calls).toHaveLength(4);
  expect(calls[3].route).toBe("jobs/input");
  expect(calls[3].body.text).toBe(longText);
  expect(calls[3].body.clientId).toBe(calls[2].body.clientId);
});

it("does not restore a failed job reply target after attaching a screenshot or quoting a message in the same group", async () => {
  const topics = [
    {
      conversationId: "group-job-media",
      title: "群聊附件与引用",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_job_media", chatName: "群聊附件引用群", inline: true },
      last_activity_at: 400,
      message_count: 2,
      unread_count: 0,
      activeTask: null,
    },
  ];
  const mediaState: State = {
    ...state,
    config: { id: "default", default_model: "gpt-4o" },
    modelStatus: { agent: { ready: true, provider: "OpenAI" } },
    bots: [{ id: "agent", name: "开发专家", instructions: "", read_seq: 1, topic_count: 1, topic_unread_count: 0, unread_count: 0 }],
    jobs: [
      {
        id: "job-media", botId: "agent", title: "群聊排查任务", stage: "question", taskId: "t-job-media",
        originTaskId: null, todoId: null, todoVersion: null, todoStatus: null, progress: null,
        latestReport: { id: "rep-media", state: "question", summary: "请确认群内参数", question: "请确认群内参数", messageId: "m-job-media", createdAt: 400 },
        createdAt: 400, endedAt: null, externalGroup: true,
      },
    ],
  };
  let rejectJobInput: ((reason?: unknown) => void) | undefined;
  const calls: Array<{ route: string; body: Record<string, unknown> }> = [];
  fixture.api.mockImplementation(async (route: string, body?: Record<string, unknown>) => {
    if (route.startsWith("state?view=workspace")) return mediaState;
    if (route.startsWith("agents/topics?")) return { topics };
    if (route.startsWith("agents/messages?")) {
      if (route.includes("conversationId=group-job-media")) {
        return {
          messages: [
            {
              id: "m-job-media", seq: 1, role: "assistant", kind: "message",
              content: "后台任务「群聊排查任务」\n请确认群内参数",
              task_id: "t-job-media", job_id: "job-media", job_title: "群聊排查任务", job_state: "question",
              conversation_id: "group-job-media", created_at: 400,
            },
            {
              id: "m-normal-1", seq: 2, role: "assistant", kind: "message",
              content: "群内参考消息",
              conversation_id: "group-job-media", created_at: 410,
            },
          ],
          sync, streaming: [], hasMore: false,
        };
      }
      return { messages: [], sync, streaming: [], hasMore: false };
    }
    if (route === "attachments") return { id: "file-shot", name: "shot.png", mime: "image/png", size: 4 };
    if (route === "jobs/input") {
      calls.push({ route, body: body ?? {} });
      return await new Promise<never>((_resolve, reject) => { rejectJobInput = reject; });
    }
    if (route === "agents/input") {
      calls.push({ route, body: body ?? {} });
      return { conversationId: "group-job-media" };
    }
    return {};
  });

  await act(async () => { root.render(createElement(AgentDesktop, { key: "group-job-media-quote-rev" })); });
  const toggle = container.querySelector<HTMLButtonElement>(".assistant-inspector-toggle");
  if (toggle?.getAttribute("aria-expanded") !== "true") {
    await act(async () => { toggle!.click(); });
  }
  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });

  // Sub-case A: Pasting a screenshot while jobs/input is in-flight bumps draftRevision so rejection never restores old job reply.
  await act(async () => { container.querySelector<HTMLButtonElement>(".job-response-actions button")!.click(); });
  await type("旧任务截图前回答");
  await enter();
  expect(calls).toHaveLength(1);
  expect(calls[0].route).toBe("jobs/input");

  const png = new File([Uint8Array.from([1, 2, 3, 4])], "shot.png", { type: "image/png" });
  const pasteShot = new Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(pasteShot, "clipboardData", {
    value: { items: [{ kind: "file", type: "image/png", getAsFile: () => png }], files: [] },
  });
  await act(async () => { composer().dispatchEvent(pasteShot); });
  await act(async () => {
    for (let i = 0; i < 50 && !container.querySelector(".attachment-image-draft:not(.is-uploading)"); i += 1) {
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
  });
  expect(container.querySelector(".attachment-image-draft:not(.is-uploading)")).not.toBeNull();

  await act(async () => { container.querySelector<HTMLButtonElement>(".topic-context button")!.click(); });
  await act(async () => { rejectJobInput?.(new Error("超时")); });
  await act(async () => { container.querySelector<HTMLButtonElement>(".group-chat-row")!.click(); });
  expect(container.querySelector(".attachment-image-draft:not(.is-uploading)")).not.toBeNull();
  expect(container.querySelector(".reply-job-bar")).toBeNull();
  expect(composer().value).toBe("");
  await enter();
  expect(calls).toHaveLength(2);
  expect(calls[1].route).toBe("agents/input");
  expect(calls[1].body).toEqual(expect.objectContaining({
    botId: "agent",
    conversationId: "group-job-media",
    attachments: ["file-shot"],
  }));

  // Sub-case B: Quoting a message while jobs/input is in-flight bumps draftRevision so rejection never restores old job reply.
  await act(async () => { container.querySelector<HTMLButtonElement>(".job-response-actions button")!.click(); });
  await type("旧任务引用前回答");
  await enter();
  expect(calls).toHaveLength(3);
  expect(calls[2].route).toBe("jobs/input");

  await act(async () => { container.querySelector<HTMLElement>('[data-message-id="m-normal-1"] .bubble p')!.click(); });
  await act(async () => { container.querySelector<HTMLButtonElement>('[data-message-id="m-normal-1"] [title="引用回复"]')!.click(); });
  expect(container.querySelector(".quote-bar")?.textContent).toContain("群内参考消息");
  expect(container.querySelector(".reply-job-bar")).toBeNull();

  await act(async () => { rejectJobInput?.(new Error("超时")); });
  expect(container.querySelector(".quote-bar")?.textContent).toContain("群内参考消息");
  expect(container.querySelector(".reply-job-bar")).toBeNull();
  expect(composer().value).toBe("");

  await type("引用后的新回复");
  await enter();
  expect(calls).toHaveLength(4);
  expect(calls[3].route).toBe("agents/input");
  expect(calls[3].body).toEqual(expect.objectContaining({
    botId: "agent",
    conversationId: "group-job-media",
    text: "> 开发专家：群内参考消息\n\n引用后的新回复",
  }));
});

it("scrolls to the latest message by default when there are no unread messages, including when returning from settings", async () => {
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  const originalHeight = Object.getOwnPropertyDescriptor(Element.prototype, "scrollHeight")!.get!;
  const height = vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: Element) {
    return this.classList.contains("transcript") ? 400 : originalHeight.call(this);
  });
  const transcriptTop = () => container.querySelector<HTMLElement>(".transcript")?.scrollTop;
  try {
    const readMessages = [
      { id: "r-1", seq: 1, role: "user", kind: "message", content: "早前的提问", created_at: 100 },
      { id: "r-2", seq: 2, role: "assistant", kind: "message", content: "早前的回复", created_at: 200 },
      { id: "r-3", seq: 3, role: "assistant", kind: "message", content: "最后一条消息", created_at: 300 },
    ];
    const readState: State = {
      ...state,
      bots: [{ id: "agent", name: "Fixture", instructions: "", read_seq: 3, unread_count: 0, topic_unread_count: 0 }],
    };
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return readState;
      if (route.startsWith("agents/messages")) return { messages: /[?&]after=[1-9]/.test(route) ? [] : readMessages, sync, streaming: [], hasMore: false };
      if (route === "clients") return { sessions: [] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "read-default-bottom" })); });

    expect(container.querySelector('[data-unread-target="true"]')).toBeNull();
    expect(transcriptTop()).toBe(400);

    // Open Settings from the sidebar's account row and return through Bot: the newly mounted transcript must jump to bottom again.
    await act(async () => { container.querySelector<HTMLButtonElement>(".workspace-account-settings")!.click(); });
    expect(container.querySelector('[data-page="settings"]')).toBeTruthy();
    expect(container.querySelector(".workspace-tabs-rail")).toBeNull();

    await act(async () => { container.querySelector<HTMLButtonElement>('.side-switch [data-tab="bot"]')!.click(); });
    expect(container.querySelector('[data-page="agent"]')).toBeTruthy();
    expect(transcriptTop()).toBe(400);
  } finally {
    height.mockRestore();
  }
});

it("fits a saved wide sidebar to a narrow window without losing its preferred width", async () => {
  localStorage.setItem("nexagent.railWidth", "510");
  vi.stubGlobal("innerWidth", 760);
  await act(async () => { root.render(createElement(AgentDesktop, { key: "narrow-workspace" })); });
  const handle = container.querySelector<HTMLElement>('.na-resize[role="separator"]')!;
  expect(handle.getAttribute("aria-valuenow")).toBe("300");
  expect(handle.getAttribute("aria-valuemax")).toBe("300");
  vi.stubGlobal("innerWidth", 1440);
  await act(async () => { window.dispatchEvent(new Event("resize")); });
  expect(handle.getAttribute("aria-valuenow")).toBe("510");
  expect(localStorage.getItem("nexagent.railWidth")).toBe("510");
});

function mockAgentDirectory() {
  class FakeWebSocket {
    static OPEN = 1;
    readyState = 1;
    addEventListener() {}
    removeEventListener() {}
    send() {}
    close() {}
  }
  vi.stubGlobal("WebSocket", FakeWebSocket);
  const sampleSession = cliSession({ nativeId: "s1", title: "修复登录", lastActivityAt: Date.now() });
  const payload = {
    devices: [cliDevice()],
    sessions: [sampleSession],
    requests: [],
    runs: [],
    workbench: [],
    queues: [],
    items: [],
    more: false,
    source: "none",
    queue: { key: sampleSession.key, paused: false, pauseReason: null, items: [] },
    notes: [],
    available: false,
  };
  const board = {
    at: sampleSession.lastActivityAt, dispatches: [], runs: [{
      id: "run", leadKey: sampleSession.key, title: "登录联调", status: "active",
      createdAt: sampleSession.lastActivityAt, updatedAt: sampleSession.lastActivityAt, tasks: [],
    }],
  };
  const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async url =>
    new Response(JSON.stringify(url === "/api/cli-agents/board" ? board : payload), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    }),
  );
  return fetchSpy;
}

it("keeps one mobile tab bar in sync with the directory on header and Android back", async () => {
  const originalMatchMedia = mockPhoneWidth();
  const fetchSpy = mockAgentDirectory();
  fixture.desktop = { platform: "android", minimize: vi.fn() };
  try {
    await import("./cli-agents/CliAgentsWorkspace");
    const commits: [string, boolean][] = [];
    const tabs = () => container.querySelector<HTMLElement>(".workspace-tabs-top")!;
    const onRender = () => {
      const view = container.querySelector(".cli-app")?.getAttribute("data-mobile");
      if (view) commits.push([view, tabs().hidden]);
    };
    await act(async () => { root.render(createElement(Profiler, { id: "mobile", onRender }, createElement(AgentDesktop))); });
    const bar = tabs();
    const icon = bar.querySelector("img");
    expect(icon).toBeTruthy();
    const press = async (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
    await press('.workspace-tabs-top [data-tab="agent"]');
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    const directory = container.querySelector<HTMLElement>(".cli-side")!;
    for (const back of ["header", "android"]) {
      await press('.cli-side button[title="修复登录"]');
      expect(tabs()).toBe(bar);
      expect(bar.hidden).toBe(true);
      expect(directory.hasAttribute("inert")).toBe(true);
      if (back === "header") await press(".cli-pane .cli-back");
      else await act(async () => { window.dispatchEvent(new Event("nex-android-back")); });
      expect(tabs()).toBe(bar);
      expect(bar.hidden).toBe(false);
      expect(bar.querySelector("img")).toBe(icon);
      expect(container.querySelector(".cli-side")).toBe(directory);
      expect(directory.hasAttribute("inert")).toBe(false);
    }
    await press(".cli-side .na-tasks-entry");
    await press(".tb-run-card .tb-row-main");
    await press(".tb-run-lead");
    expect(container.querySelector('.cli-pane [aria-label="返回任务"]')).not.toBeNull();
    await act(async () => { window.dispatchEvent(new Event("nex-android-back")); });
    expect(container.querySelector(".task-board:not([hidden]) .tb-run-card")?.getAttribute("data-expanded")).toBe("1");
    expect(directory.hasAttribute("inert")).toBe(true);
    expect(bar.hidden).toBe(true);
    await press(".tb-back");
    expect(directory.hasAttribute("inert")).toBe(false);
    expect(tabs()).toBe(bar);
    expect(bar.hidden).toBe(false);
    expect(commits).toContainEqual(["pane", true]);
    expect(commits).toContainEqual(["list", false]);
    expect(commits.every(([view, hidden]) => hidden === (view === "pane"))).toBe(true);
    expect(fixture.desktop.minimize).not.toHaveBeenCalled();
    expect(fetchSpy.mock.calls.filter(([url]) => url === "/api/cli-agents")).toHaveLength(1);
  } finally {
    window.matchMedia = originalMatchMedia;
    fetchSpy.mockRestore();
  }
});

it("keeps the NexAgent session list sidebar when opening settings from NexAgent and exits settings cleanly", async () => {
  const fetchSpy = mockAgentDirectory();
  const clickTab = async (tab: "bot" | "agent") => {
    await act(async () => { container.querySelector<HTMLButtonElement>(`.side-switch [data-tab="${tab}"]`)!.click(); });
  };
  const openSettingsFromAccount = async () => {
    await act(async () => { container.querySelector<HTMLButtonElement>(".workspace-account-settings")!.click(); });
  };
  try {
    await import("./cli-agents/CliAgentsWorkspace");
    fixture.api.mockImplementation(async (route: string) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
      if (route === "clients") return { sessions: [] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "nexagent-settings-return" })); });

    const rail = () => container.querySelector<HTMLElement>('.na-resize[role="separator"]')!;
    const width = () => container.querySelector<HTMLElement>(".rk-workspace")!.style.getPropertyValue("--lw");
    const resize = async (key: string) => act(async () => {
      rail().dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
    });
    expect(width()).toBe("320px");
    await resize("ArrowRight");
    expect(width()).toBe("332px");
    // Switch into NexAgent mode via the Agent tab and let the session snapshot populate the left sidebar.
    expect(container.querySelector(".mode-switcher-button")).toBeNull();
    await clickTab("agent");
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    expect(container.querySelector('[data-page="cli"]')).toBeTruthy();
    expect(container.querySelector(".contact-sidebar .agent-session-groups")?.textContent).toContain("修复登录");

    const directoryReads = () => fetchSpy.mock.calls.filter(([url]) => url === "/api/cli-agents").length;
    expect(directoryReads()).toBe(1);
    expect(width()).toBe("332px");
    await resize("ArrowLeft");
    expect(rail().getAttribute("aria-valuenow")).toBe("320");
    await clickTab("bot");
    expect(container.querySelector('[data-page="cli"]')).toBeNull();
    expect(width()).toBe("320px");
    await clickTab("agent");
    expect(container.querySelector(".contact-sidebar .agent-session-groups")?.textContent).toContain("修复登录");
    expect(directoryReads()).toBe(1);

    const directory = container.querySelector(".contact-sidebar .agent-session-groups");
    for (const next of [
      { ...sync, bootId: "restarted" },
      { ...sync, bootId: "restarted", privacyEpoch: 2, callRetention: { since: 1, tasks: ["historic"] } },
    ]) {
      state = { ...state, sync: next };
      await act(async () => { sources.at(-1)!.emit("change", next); });
      expect(container.querySelector(".contact-sidebar .agent-session-groups")).toBe(directory);
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 240)); });
      expect(container.querySelector(".contact-sidebar .agent-session-groups")).toBe(directory);
      expect(directoryReads()).toBe(1);
    }

    // Settings from the account row keeps the NexAgent session list beside it and returns cleanly to NexAgent.
    await openSettingsFromAccount();
    expect(container.querySelector('[data-page="settings"]')).toBeTruthy();
    expect(container.querySelector(".preferences-page")).toBeTruthy();
    expect(container.querySelector(".contact-sidebar .agent-session-groups")?.textContent).toContain("修复登录");
    await act(async () => { container.querySelector<HTMLButtonElement>(".settings-exit-button")!.click(); });
    expect(container.querySelector('[data-page="cli"]')).toBeTruthy();
    expect(container.querySelector(".me-page")).toBeNull();

    // Choosing Agent again keeps NexAgent as it is, without refetching the directory.
    await clickTab("agent");
    expect(container.querySelector('[data-page="cli"]')).toBeTruthy();
    expect(container.querySelector('[data-page="agent"]')).toBeNull();
    expect(directoryReads()).toBe(1);
  } finally {
    fetchSpy.mockRestore();
  }
});

describe("Web todo surfaces", () => {
  const today = "2026-12-05";
  function todo(id: string, patch: Partial<TodoItem> = {}): TodoItem {
    return { id, title: id, owner: "agent", date: today, status: "todo", description: "", steps: [], log: [], priority: "普通",
      taskId: null, taskStatus: null, result: "", version: 7, createdAt: 1, updatedAt: 2, ...patch };
  }
  async function showTodos(items: TodoItem[], messages: object[] = [], dailyPanel = false) {
    state = { ...state, todoSummary: { date: today, overdue: 1, dueToday: 1, review: 1, total: 3, attention: true, dailyPanel, dailyPanelEnabled: true } };
    fixture.api.mockImplementation(async (route: string, data?: Record<string, unknown>) => {
      if (route.startsWith("state?view=workspace")) return state;
      if (route.startsWith("agents/messages")) {
        const after = new URLSearchParams(route.split("?")[1]).get("after");
        return { sync, messages: after && Number(after) > 0 ? [] : messages, streaming: [], hasMore: false };
      }
      if (route === "todos") return { items: [...items] };
      if (route === "todos/daily-panel") {
        const summary = state.todoSummary!;
        state = { ...state, todoSummary: { ...summary, dailyPanel: false,
          dailyPanelEnabled: data?.action === "shown" ? summary.dailyPanelEnabled : data?.action === "enable" } };
        return { ok: true };
      }
      if (route === "clients") return { sessions: [] };
      return {};
    });
    await act(async () => { root.render(createElement(AgentDesktop, { key: "todo-fixture" })); });
  }
  async function renderCalendar(next: State, initialItem?: TodoItem) {
    await act(async () => {
      root.render(createElement(TodoWorkspace, { state: next, initialItem, sidebar: null, dark: false,
        collapsed: false, onNavigation: () => {}, onOpenAgent: () => {} }));
    });
  }
  const click = (button: HTMLButtonElement) => act(async () => { button.click(); });
  const button = (parent: ParentNode, text: string) =>
    [...parent.querySelectorAll<HTMLButtonElement>("button")].find(b => b.textContent?.trim() === text)!;
  const message = (seq: number, fields: object) => ({ id: `m${seq}`, role: "assistant", kind: "message", content: "已记录", seq, created_at: seq, ...fields });

  it("accepts and revises only the inspected assistant's open todos using the version displayed", async () => {
    await showTodos([todo("评审交付", { status: "review" }), todo("已结束", { status: "done" }), todo("他人的", { owner: "other" })]);
    const toggle = container.querySelector<HTMLButtonElement>(".assistant-inspector-toggle")!;
    if (toggle.getAttribute("aria-expanded") !== "true") await click(toggle);
    const group = container.querySelector<HTMLElement>('[aria-label="助手待办"]')!;
    expect(group.textContent).toContain("评审交付");
    expect(group.textContent).not.toMatch(/已结束|他人的/);
    await click(button(group, "验收"));
    expect(fixture.api).toHaveBeenCalledWith("todos/action", { id: "评审交付", version: 7, action: "complete", clientId: expect.any(String) });
    await click(button(group, "修改"));
    const form = container.querySelector<HTMLFormElement>('.modal form')!;
    form.querySelector("textarea")!.value = "请附上截图";
    await act(async () => { form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    expect(fixture.api).toHaveBeenCalledWith("todos/action", { id: "评审交付", version: 7, action: "start", feedback: "请附上截图", clientId: expect.any(String) });
  });

  it("uses the multiple-card projection once per link, handles the single fallback, and opens the current item", async () => {
    const past = todo("one", { title: "当前标题", date: "2026-12-01" });
    const saved = { id: past.id, action: "save" }, deleted = { id: "gone", action: "delete" };
    await showTodos([past], [message(1, { todos: [saved, deleted], todo: deleted }), message(2, { todo: saved })]);
    const cards = container.querySelectorAll(".todo-chat-card");
    expect(cards).toHaveLength(3);
    expect(cards[0].textContent).toContain("当前标题");
    expect(cards[1].textContent).toContain("这条待办已删除");
    expect(cards[2].textContent).toContain("当前标题");
    expect(fixture.api.mock.calls.filter(([route]) => route === "todos")).toHaveLength(1);
    await click(cards[0].querySelector<HTMLButtonElement>(".todo-line-title")!);
    expect(container.querySelector(".todo-edit-title")?.textContent).toBe(past.title);
    expect(container.querySelector(".calendar-range h2")?.textContent).toContain("12月1日");
  });

  it("sends today's server date by default and explicit null from the quick-add date chip", async () => {
    HTMLElement.prototype.showPopover ??= function () {};
    HTMLElement.prototype.hidePopover ??= function () {};
    await showTodos([]);
    const entry = container.querySelector<HTMLButtonElement>(".todo-entry[aria-label^='待办']")!;
    expect(entry.querySelector(".contact-unread")?.textContent).toBe("3");
    await click(entry);
    const form = container.querySelector<HTMLFormElement>(".todo-quick")!;
    const quickInput = form.querySelector<HTMLInputElement>('[aria-label="快速添加待办"]')!;
    expect(quickInput.placeholder).toBe("添加待办");
    const submit = async (title: string) => {
      const input = form.querySelector<HTMLInputElement>('[aria-label="快速添加待办"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, title);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await act(async () => { form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
    };
    await submit("有日期");
    expect(fixture.api).toHaveBeenCalledWith("todos/save", expect.objectContaining({ title: "有日期", date: today, version: 0 }));
    await click(form.querySelector<HTMLButtonElement>('[aria-label="新待办日期"]')!);
    await click(button(form.querySelector(".picker-calendar")!, "无日期"));
    await submit("无日期");
    expect(fixture.api).toHaveBeenCalledWith("todos/save", expect.objectContaining({ title: "无日期", date: null, version: 0 }));
  });

  it("refreshes todo details for a numeric todo revision or date change, falling back to the cursor", async () => {
    await showTodos([]);
    const summary = state.todoSummary!;
    const render = (cursor: number, rev?: number, date = today) => renderCalendar({
      ...state, sync: { ...sync, cursor }, todoSummary: { ...summary, date, rev },
    });
    const reads = () => fixture.api.mock.calls.filter(([route]) => route === "todos").length;
    await render(10, 0);
    const before = reads();
    await render(11, 0);
    expect(reads()).toBe(before);
    await render(11, 1);
    expect(reads()).toBe(before + 1);
    await render(11, 1, "2026-12-06");
    expect(reads()).toBe(before + 2);
    await render(11);
    await render(12);
    expect(reads()).toBe(before + 4);
  });

  it("hides the inbox and every date-clearing option in a workspace from an older Core", async () => {
    const legacy = todo("任务");
    await showTodos([legacy]);
    await renderCalendar({ ...state, todoSummary: undefined }, legacy);
    expect(container.querySelector(".unscheduled-tray")).toBeNull();
    expect(container.querySelectorAll(".picker-clear")).toHaveLength(0);
    await click(container.querySelector<HTMLButtonElement>(".todo-edit-title")!);
    expect(container.querySelector("dialog[open]")).toBeTruthy();
    expect(container.querySelectorAll(".picker-clear")).toHaveLength(0);
    expect(container.querySelector<HTMLInputElement>('dialog input[name="date"]')?.value).toBe(legacy.date);
  });

  it.each(["workspace", "daily panel"])("reports a partially successful bulk move once in the %s", async surface => {
    const daily = surface === "daily panel";
    await showTodos([todo("第一项", { date: "2026-12-02" }), todo("第二项", { date: "2026-12-03" })], [], daily);
    if (!daily) await click(container.querySelector<HTMLButtonElement>(".todo-entry[aria-label^='待办']")!);
    const view = container.querySelector(daily ? ".daily-todo-panel" : ".todo-app")!;
    fixture.api.mockResolvedValueOnce({}).mockRejectedValueOnce(Object.assign(new Error("保存失败"), { status: 503 }));
    await click(button(view, "全部改到今天"));
    const reports = [...view.querySelectorAll('[role="status"]')].filter(row => row.textContent === "已改到今天 1 项，1 项未能修改");
    expect(reports).toHaveLength(1);
  });

  it.each([
    { status: "todo" as const, owner: "agent", action: "交给Fixture", toast: "已交给 AI" },
    { status: "running" as const, owner: "agent", action: "停止执行", toast: "正在停止" },
    { status: "todo" as const, owner: "me", action: "标记完成", toast: "已更新待办" },
  ])("restores the workspace toast for $action", async ({ status, owner, action, toast }) => {
    const row = todo("处理任务", { status, owner, taskId: status === "running" ? "task" : null });
    await showTodos([row]);
    await renderCalendar(state, row);
    await click(button(container.querySelector(".todo-detail-footer")!, action));
    expect(container.querySelector(".todo-toast")?.textContent).toBe(toast);
  });

  it.each([true, false])("refreshes three seconds after Shanghai midnight and bounds retries (Core rolls over: %s)", async rollover => {
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    try {
      vi.setSystemTime(new Date("2026-12-05T15:59:59.998Z"));
      await showTodos([]);
      const reads = () => fixture.api.mock.calls.filter(([route]) => route.startsWith("state?view=workspace")).length;
      const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
      const before = reads();
      await tick(3_001);
      expect(reads()).toBe(before);
      await tick(1);
      expect(reads()).toBe(before + 1);
      await tick(29_999);
      expect(reads()).toBe(before + 1);
      if (rollover) state = { ...state, todoSummary: { ...state.todoSummary!, date: "2026-12-06" } };
      await tick(1);
      expect(reads()).toBe(before + 2);
      await tick(90_000);
      expect(reads()).toBe(before + (rollover ? 2 : 4));
    } finally { vi.useRealTimers(); }
  });

  it("aborts an in-flight midnight reload on unmount and leaves no retry behind", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    try {
      vi.setSystemTime(new Date("2026-12-05T16:00:01.000Z"));
      await showTodos([]);
      let finish!: (result: State) => void;
      fixture.api.mockImplementationOnce(() => new Promise<State>(resolve => { finish = resolve; }));
      await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
      const [route, , signal] = fixture.api.mock.calls.at(-1)!;
      expect(route).toMatch(/^state\?view=workspace/);
      await act(async () => { root.render(null); });
      expect(signal.aborted).toBe(true);
      const calls = fixture.api.mock.calls.length;
      await act(async () => { finish(state); await vi.advanceTimersByTimeAsync(120_000); });
      expect(fixture.api.mock.calls).toHaveLength(calls);
    } finally { vi.useRealTimers(); }
  });

  it("acknowledges the daily panel once, shares its preference with settings and keeps locked overdue rows visible", async () => {
    await showTodos([todo("锁定", { date: "2026-12-04", status: "running", taskId: "job" }), todo("今天处理"),
      todo("交付", { date: "2026-12-03", status: "review" }), todo("收件箱条目", { date: "" })], [], true);
    const panel = container.querySelector<HTMLDialogElement>(".daily-todo-panel")!;
    expect(fixture.api.mock.calls.filter(([route, data]) => route === "todos/daily-panel" && data.action === "shown")).toHaveLength(1);
    expect(panel.querySelector('[aria-label="已过期"]')?.textContent).toContain("锁定");
    expect(panel.querySelector('[aria-label="已过期"]')?.textContent).not.toContain("交付");
    expect(button(panel, "改到今天").disabled).toBe(true);
    expect(panel.textContent).not.toContain("收件箱条目");
    expect(panel.querySelector(".todo-preference label")?.textContent).toBe("每天首次打开时显示");
    await act(async () => { panel.querySelector("input")!.click(); });
    expect(fixture.api).toHaveBeenCalledWith("todos/daily-panel", { action: "disable" });
    expect(panel.querySelector("input")!.checked).toBe(false);
    await click(button(panel, "打开待办"));
    expect(container.querySelector(".daily-todo-panel")).toBeNull();
    expect(container.querySelector(".todo-overdue-group")?.textContent).toContain("交付");
    for (const view of ["日", "周", "月"]) {
      await click(container.querySelector<HTMLButtonElement>(`.period-switch [aria-label="${view}"]`)!);
      expect(container.querySelector(".unscheduled-tray")?.textContent).toContain("收件箱条目");
    }
    await click(container.querySelector<HTMLButtonElement>(".workspace-account-settings")!);
    const preference = container.querySelector<HTMLInputElement>(".preferences-page .todo-preference input")!;
    expect(preference.closest("label")?.textContent).toBe("每天首次打开时显示");
    expect(preference.checked).toBe(false);
    await act(async () => { preference.click(); });
    expect(fixture.api).toHaveBeenCalledWith("todos/daily-panel", { action: "enable" });
  });

  it("closes todo detail before returning to the mobile contact list on left-edge back", async () => {
    const originalMatchMedia = window.matchMedia;
    window.matchMedia = ((query: string) => ({
      matches: query === "(min-width: 721px)" ? false : originalMatchMedia(query).matches,
      media: query,
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      dispatchEvent: () => false,
    })) as typeof window.matchMedia;
    try {
      fixture.desktop = { platform: "android", minimize: vi.fn() };
      const item = todo("手机端待办详情");
      await showTodos([item]);
      await click(container.querySelector<HTMLButtonElement>(".todo-entry[aria-label^='待办']")!);
      expect(container.querySelector(".todo-app")).not.toBeNull();

      // Open detail drawer on mobile, then trigger back gesture: closes detail first without leaving todos.
      await click(container.querySelector<HTMLButtonElement>(".todo-row-content")!);
      expect(container.querySelector(".todo-app")?.getAttribute("data-mobile-detail")).toBe("open");
      await act(async () => { window.dispatchEvent(new Event("nex-android-back")); });
      expect(container.querySelector(".todo-app")?.getAttribute("data-mobile-detail")).toBe("closed");

      // Next back gesture returns to the mobile contact sidebar instead of dropping into a chat.
      await act(async () => { window.dispatchEvent(new Event("nex-android-back")); });
      expect(container.querySelector(".todo-app")).toBeNull();
      expect(container.querySelector(".contact-sidebar.is-open")).not.toBeNull();

      // Re-entering todos and tapping the top-left button opens the contact sidebar cleanly.
      await click(container.querySelector<HTMLButtonElement>(".todo-entry[aria-label^='待办']")!);
      expect(container.querySelector(".todo-app")).not.toBeNull();
      await click(container.querySelector<HTMLButtonElement>(".todo-mobile-nav")!);
      expect(container.querySelector(".todo-app .contact-sidebar.is-open")).not.toBeNull();
    } finally {
      fixture.desktop = undefined;
      window.matchMedia = originalMatchMedia;
    }
  });
});

it("reopens the mention menu and resets its index on repeated identical drafts after editing", async () => {
  state = { ...state, bots: [...state.bots, { id: "alpha", name: "Alpha", instructions: "" }, { id: "beta", name: "Beta", instructions: "" }] };
  await act(async () => { root.render(createElement(AgentDesktop, { key: "mention-revision" })); });

  const selected = () => container.querySelector(".at-menu button.selected strong")?.textContent;
  await type("@");
  expect(container.querySelectorAll(".at-menu button")).toHaveLength(2);
  expect(selected()).toBe("@Alpha");

  await enter({ key: "Escape" });
  expect(container.querySelector(".at-menu")).toBeNull();

  // Deleting and retyping the exact same "@" text must reopen the menu instead of reusing dismissed state.
  await type("");
  await type("@");
  expect(container.querySelectorAll(".at-menu button")).toHaveLength(2);
  expect(selected()).toBe("@Alpha");

  // Moving selection and editing back to the same text must reset selection to index 0.
  await enter({ key: "ArrowDown" });
  expect(selected()).toBe("@Beta");
  await type("");
  await type("@");
  expect(selected()).toBe("@Alpha");

  await enter({ key: "ArrowDown" });
  await enter({ key: "Tab" });
  expect(composer().value).toBe("@Beta ");
  expect(container.querySelector(".at-menu")).toBeNull();
});

it("hides composer companions via right-click menu with undo and syncs with General settings and 10-device cap badge", async () => {
  const future = Date.now() + 86_400_000;
  fixture.api.mockImplementation(async (route: string) => {
    if (route.startsWith("state?view=workspace")) return state;
    if (route.startsWith("agents/messages")) return { sync, messages: [], streaming: [], hasMore: false };
    if (route === "clients") {
      return {
        currentSessionId: "s-1",
        maxSessions: 10,
        sessions: [
          { session_id: "s-1", name: "MacBook Air", last_seen_at: Date.now(), expires_at: future },
          { session_id: "s-2", name: "iPhone", last_seen_at: Date.now() - 1000, expires_at: future },
        ],
      };
    }
    return {};
  });
  await act(async () => { root.render(createElement(AgentDesktop, { key: "companions-general-settings" })); });

  const pets = container.querySelector<HTMLDivElement>(".na-pets")!;
  expect(pets).toBeTruthy();

  await act(async () => {
    pets.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 600, clientY: 500 }));
  });
  const menu = container.querySelector<HTMLDivElement>(".na-pet-ctx-menu")!;
  expect(menu).toBeTruthy();
  expect(menu.textContent).toContain("隐藏桌宠");
  expect(menu.textContent).toContain("通用设置…");

  const hideBtn = [...menu.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("隐藏桌宠"))!;
  await act(async () => { hideBtn.click(); });
  expect(localStorage.getItem("nexbot.companions")).toBe("0");
  expect(container.querySelector(".na-pets")).toBeNull();
  const toast = container.querySelector<HTMLDivElement>(".na-pet-undo-toast")!;
  expect(toast).toBeTruthy();

  await act(async () => { toast.querySelector<HTMLButtonElement>(".na-pet-toast-undo")!.click(); });
  expect(localStorage.getItem("nexbot.companions")).toBe("1");
  expect(container.querySelector(".na-pets")).toBeTruthy();
  expect(container.querySelector(".na-pet-undo-toast")).toBeNull();

  await act(async () => {
    container.querySelector<HTMLDivElement>(".na-pets")!.dispatchEvent(
      new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 600, clientY: 500 }),
    );
  });
  const openGeneralBtn = [...container.querySelectorAll<HTMLButtonElement>(".na-pet-ctx-menu button")].find((b) => b.textContent?.includes("通用设置"))!;
  await act(async () => { openGeneralBtn.click(); });
  expect(container.querySelector(".preferences-panel-general h2")?.textContent).toBe("通用");

  const companionSwitch = container.querySelector<HTMLButtonElement>('[role="switch"][aria-label="输入框桌宠"]')!;
  expect(companionSwitch.getAttribute("aria-checked")).toBe("true");
  await act(async () => { companionSwitch.click(); });
  expect(localStorage.getItem("nexbot.companions")).toBe("0");
  expect(companionSwitch.getAttribute("aria-checked")).toBe("false");

  const accountNav = [...container.querySelectorAll<HTMLButtonElement>(".preferences-nav button")].find((el) => el.textContent === "账号与登录设备")!;
  await act(async () => { accountNav.click(); });
  expect(container.querySelector(".preferences-section-heading .preferences-status")?.textContent).toBe("2 / 10");
});

it("annotates selected bot message text, queues a composer notes chip, sends serialized notes, and renders sent notes pill", async () => {
  const rows: Array<Record<string, unknown>> = [
    { id: "m-reply", seq: 1, role: "assistant", kind: "message", content: "这是一段包含重点内容的回复", created_at: 1000 },
  ];
  const sentInputs: Array<Record<string, unknown>> = [];
  fixture.api.mockImplementation(async (route: string, body?: unknown) => {
    if (route.startsWith("state?view=workspace")) return state;
    if (route.startsWith("agents/messages")) return { sync, messages: rows, streaming: [], hasMore: false };
    if (route === "agents/input" && body && typeof body === "object") {
      const payload = body as Record<string, unknown>;
      sentInputs.push(payload);
      rows.push({ id: "m-user", seq: 2, role: "user", kind: "message", content: String(payload.text ?? ""), created_at: 2000 });
      return {};
    }
    return {};
  });
  await act(async () => { root.render(createElement(AgentDesktop, { key: "bot-inline-annotations" })); });

  const paragraph = container.querySelector('[data-message-id="m-reply"] .markdown p')!;
  expect(paragraph).not.toBeNull();
  const selection = window.getSelection()!;
  try {
    await act(async () => {
      const range = document.createRange();
      range.setStart(paragraph.firstChild!, 6);
      range.setEnd(paragraph.firstChild!, 10);
      range.getBoundingClientRect = () => new DOMRect(40, 80, 60, 18);
      selection.removeAllRanges();
      selection.addRange(range);
      paragraph.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
    });
    const menu = container.querySelector<HTMLElement>(".na-note-editor")!;
    expect(menu).not.toBeNull();
    expect(menu.textContent).toContain("添加注释");
    expect(menu.textContent).not.toContain("引用");

    const addBtn = [...menu.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("添加注释"))!;
    await act(async () => { addBtn.click(); });
    const noteInput = container.querySelector<HTMLInputElement>(".na-note-input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(noteInput, "展开解释一下");
      noteInput.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => { container.querySelector<HTMLButtonElement>(".na-save-note")!.click(); });

    expect(container.querySelector(".na-notes-chip")?.textContent).toContain("1 条注释");
    await act(async () => {
      container.querySelector<HTMLFormElement>(".composer")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(sentInputs).toHaveLength(1);
    expect(sentInputs[0]?.text).toBe("引用「重点内容」\n注释：展开解释一下");
    expect(container.querySelector(".na-notes-chip")).toBeNull();

    const sentPill = container.querySelector<HTMLButtonElement>('[data-message-id="m-user"] .na-sent-notes-pill')!;
    expect(sentPill).not.toBeNull();
    expect(sentPill.textContent).toContain("1 条注释");
    await act(async () => { sentPill.click(); });
    expect(container.querySelector(".na-sent-notes-popover")?.textContent).toContain("重点内容");
    expect(container.querySelector(".na-sent-notes-popover")?.textContent).toContain("展开解释一下");
  } finally {
    selection.removeAllRanges();
  }
});
