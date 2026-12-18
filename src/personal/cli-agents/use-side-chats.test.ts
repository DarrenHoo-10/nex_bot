// @vitest-environment happy-dom
// The production side chat: nothing exists in Core until the first send, which
// makes the row, starts the session bound to it and sends the quoted message.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CliApiError } from "./api";
import { session } from "./fixtures";

const api = vi.hoisted(() => ({
  branchSession: vi.fn(),
  startSession: vi.fn(),
  sendMessage: vi.fn(),
  deleteWorkbenchSession: vi.fn(),
}));
vi.mock("./api", async (importOriginal) => ({ ...(await importOriginal<typeof import("./api")>()), ...api }));

import { PINNED_SESSIONS_KEY, pinnedStorageKey, useSideChats, type SideChatHost, type SideChatOptions } from "./use-side-chats";

const parent = session();
type Chats = ReturnType<typeof useSideChats>;
let latest: Chats;
let root: Root;
let container: HTMLDivElement;

function Harness(props: { parent?: ReturnType<typeof session>["key"] | null; sessions: ReturnType<typeof session>[]; host: SideChatHost; options?: SideChatOptions }) {
  latest = useSideChats(props.parent === undefined ? parent.key : props.parent, props.sessions, props.host, props.options);
  return null;
}

const emptyHost = () => ({ meta: new Map<string, never>() as SideChatHost["meta"], refresh: vi.fn() });
async function mount(host: SideChatHost, sessions = [parent], extra?: { parent?: ReturnType<typeof session>["key"] | null; options?: SideChatOptions }) {
  await act(async () => { root.render(createElement(Harness, { sessions, host, ...extra })); });
}
const open = (quote = "竞态条件", fresh = false) => act(async () => { await latest.open(parent, quote, "m1", fresh); });
const send = (text: string) => act(async () => { await latest.send(latest.draft!, text); });

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  localStorage.clear();
  for (const mock of Object.values(api)) mock.mockReset();
  api.branchSession.mockResolvedValue({ id: "row-side", parentId: "row-main", version: 1 });
  api.startSession.mockResolvedValue({ key: "dev1:claude:side1" });
  api.sendMessage.mockResolvedValue({ status: "sent" });
  api.deleteWorkbenchSession.mockResolvedValue({});
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("first send", () => {
  it("opens a draft tab without touching Core", async () => {
    await mount(emptyHost());
    await open();
    expect(latest.draft?.quote).toBe("竞态条件");
    expect(latest.tabs.map((tab) => tab.title)).toEqual(["竞态条件"]);
    expect(api.branchSession).not.toHaveBeenCalled();
    expect(api.startSession).not.toHaveBeenCalled();
  });

  it("creates the row, starts the bound session and sends the quote with the text, once each", async () => {
    const host = emptyHost();
    await mount(host);
    await open();
    await send("这里为什么会竞态？");
    expect(api.branchSession).toHaveBeenCalledTimes(1);
    expect(api.branchSession).toHaveBeenCalledWith(parent.key, "竞态条件", expect.any(String), "side");
    expect(api.startSession).toHaveBeenCalledTimes(1);
    expect(api.startSession).toHaveBeenCalledWith("dev1", "claude", parent.cwd, { parentId: "row-side" });
    expect(api.sendMessage).toHaveBeenCalledTimes(1);
    expect(api.sendMessage).toHaveBeenCalledWith("dev1:claude:side1", "引用「竞态条件」\n\n这里为什么会竞态？", {
      delivery: "send", clientMessageId: expect.any(String), requestId: expect.any(String),
    });
    expect(latest.draft).toMatchObject({ sent: true, target: "dev1:claude:side1", busy: false });
    expect(host.refresh).toHaveBeenCalled();
  });

  it("sends a plain message when the tab was opened without a quote", async () => {
    await mount(emptyHost());
    await open("", true);
    await send("随便问问");
    expect(api.sendMessage).toHaveBeenCalledWith("dev1:claude:side1", "随便问问", expect.anything());
    expect(api.branchSession).toHaveBeenCalledWith(parent.key, "侧边聊天", expect.any(String), "side");
  });

  it("retries a failed send without a second row or session, with the same ids", async () => {
    await mount(emptyHost());
    await open();
    api.sendMessage.mockRejectedValueOnce(new CliApiError("raw", "device_offline", 502));
    await expect(send("问题")).rejects.toThrow();
    await act(async () => {});
    expect(latest.draft?.sent).toBeFalsy();
    expect(latest.draft?.busy).toBe(false);
    await send("问题");
    expect(api.branchSession).toHaveBeenCalledTimes(1);
    expect(api.startSession).toHaveBeenCalledTimes(1);
    expect(api.sendMessage).toHaveBeenCalledTimes(2);
    const [first, second] = api.sendMessage.mock.calls;
    expect(second[0]).toBe(first[0]);
    expect(second[2].requestId).toBe(first[2].requestId);
    expect(second[2].clientMessageId).toBe(first[2].clientMessageId);
    expect(latest.draft?.sent).toBe(true);
  });

  it("reuses the row when only the start failed, and takes new ids when the words changed", async () => {
    await mount(emptyHost());
    await open();
    api.startSession.mockRejectedValueOnce(new CliApiError("raw", "device_offline", 502));
    await expect(send("问题")).rejects.toThrow();
    expect(api.sendMessage).not.toHaveBeenCalled();
    api.sendMessage.mockRejectedValueOnce(new CliApiError("raw", "busy", 409));
    await expect(send("问题")).rejects.toThrow();
    expect(api.branchSession).toHaveBeenCalledTimes(1);
    expect(api.startSession).toHaveBeenCalledTimes(2);
    expect(api.startSession.mock.calls[1][3]).toEqual({ parentId: "row-side" });
    await send("换个问法");
    expect(api.startSession).toHaveBeenCalledTimes(2);
    const [first, second] = api.sendMessage.mock.calls;
    expect(second[1]).toContain("换个问法");
    expect(second[2].requestId).not.toBe(first[2].requestId);
  });

  it("waits for a session the device has not listed yet", async () => {
    await mount(emptyHost());
    await open();
    api.sendMessage.mockRejectedValueOnce(new CliApiError("raw", "not_found", 404)).mockRejectedValueOnce(new CliApiError("raw", "not_found", 404));
    await send("问题");
    expect(api.sendMessage).toHaveBeenCalledTimes(3);
    expect(api.branchSession).toHaveBeenCalledTimes(1);
    expect(api.startSession).toHaveBeenCalledTimes(1);
  });

  it("settles a row that never got a session when its draft is closed", async () => {
    await mount(emptyHost());
    await open();
    api.startSession.mockRejectedValueOnce(new CliApiError("raw", "device_offline", 502));
    await expect(send("问题")).rejects.toThrow();
    await act(async () => { latest.close(latest.draft!.id); });
    expect(api.deleteWorkbenchSession).toHaveBeenCalledWith({ id: "row-side", expectedVersion: 1 });
    expect(latest.tabs).toEqual([]);
  });
});

describe("drafts and tabs", () => {
  it("reuses the execution tab for a new turn, keeps it separate from chats and restores it after collapse", async () => {
    await mount(emptyHost());
    const key = parent.key;
    await act(async () => latest.openExecution({ key, turnId: "one", epoch: 2 }));
    const tab = latest.selected!.id;
    await act(async () => latest.openExecution({ key, turnId: "two", epoch: 2 }));
    expect(latest.tabs).toEqual([{ id: tab, title: "执行详情" }]);
    expect(latest.execution).toMatchObject({ key, turnId: "two", epoch: 2 });
    await act(async () => latest.select(null));
    expect(latest.execution).toBeUndefined();
    await open("");
    expect(latest.draft).toBeDefined();
    await act(async () => latest.select(tab));
    expect(latest.execution?.turnId).toBe("two");
    await act(async () => latest.close(tab));
    expect(latest.execution).toBeUndefined();
    expect(latest.draft).toBeDefined();
  });
  it("keeps drafts independent and keeps them when switching tabs", async () => {
    await mount(emptyHost());
    await open("第一段");
    const first = latest.draft!;
    await open("第二段");
    const second = latest.draft!;
    expect(second.id).not.toBe(first.id);
    expect(latest.tabs.map((tab) => tab.title)).toEqual(["第一段", "第二段"]);
    await act(async () => { latest.select(first.id); });
    expect(latest.draft?.quote).toBe("第一段");
    await send("只发第一个");
    expect(api.branchSession).toHaveBeenCalledTimes(1);
    expect(api.branchSession).toHaveBeenCalledWith(parent.key, "第一段", expect.any(String), "side");
    // the second draft has not started anything and is still there
    await act(async () => { latest.select(second.id); });
    expect(latest.draft?.quote).toBe("第二段");
    expect(latest.draft?.sent).toBeFalsy();
    expect(latest.tabs).toHaveLength(2);
  });

  it("lists Core's side rows of the open session as tabs again after a reload, and nothing else", async () => {
    const side = session({ nativeId: "side1", title: "x" });
    const elsewhere = session({ nativeId: "side2", title: "y" });
    const plain = session({ nativeId: "plain", title: "z" });
    const meta = new Map<ReturnType<typeof session>["key"], { title: string; parent?: ReturnType<typeof session>["key"] | null; kind?: "fork" | "side" }>([
      [side.key, { title: "竞态条件", parent: parent.key, kind: "side" }],
      [elsewhere.key, { title: "别的", parent: plain.key, kind: "side" }],
      [plain.key, { title: "普通" }],
    ]);
    await mount({ meta, refresh: vi.fn() }, [parent, side, elsewhere, plain]);
    expect(latest.tabs).toEqual([{ id: side.key, title: "竞态条件" }]);
    await act(async () => { latest.select(side.key); });
    expect(latest.session?.key).toBe(side.key);
    // a draft that was sent shows once as the session, not twice
    await open("引文");
    api.startSession.mockResolvedValue({ key: side.key });
    await send("问");
    expect(latest.tabs.map((tab) => tab.id)).toEqual([latest.draft!.id]);
  });

  it("lists the desktop app's /btw questions of the open session as tabs (Core's sideOf), titled as the app titles them", async () => {
    const btw = session({ nativeId: "btw1", title: "这个函数为什么慢", sideOf: parent.nativeId });
    const other = session({ nativeId: "btw2", title: "别处的", sideOf: "someone-else" });
    await mount(emptyHost(), [parent, btw, other]);
    expect(latest.tabs).toEqual([{ id: btw.key, title: "这个函数为什么慢" }]);
  });

  it("does nothing outside the preview when no host is given", async () => {
    await act(async () => { root.render(createElement(() => { latest = useSideChats(parent.key, [parent]); return null; })); });
    await open();
    expect(latest.tabs).toEqual([]);
  });
});

describe("pinned sessions", () => {
  const s2 = session({ nativeId: "s2", title: "二号任务" });
  const s3 = session({ nativeId: "s3", title: "三号任务" });
  const s4 = session({ nativeId: "s4", title: "四号任务" });
  const s5 = session({ nativeId: "s5", title: "五号任务" });

  it("pins globally across main-session switches, orders before side chats, and unpins on close", async () => {
    const side = session({ nativeId: "side1", title: "侧聊", sideOf: parent.nativeId });
    const all = [parent, side, s2, s3];
    await mount(emptyHost(), all);

    await act(async () => { latest.pin(s2.key); });
    expect(latest.selected?.pinned).toBe(s2.key);
    expect(latest.session?.key).toBe(s2.key);
    expect(latest.tabs.map((tab) => tab.title)).toEqual(["二号任务", "侧聊"]);
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s2.key]);

    // Switching the main session keeps the pinned tab open and selected.
    await mount(emptyHost(), all, { parent: s3.key });
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([s2.key]);
    expect(latest.selected?.pinned).toBe(s2.key);
    expect(latest.session?.key).toBe(s2.key);

    // Closing the pinned tab unpins it and updates localStorage.
    await act(async () => { latest.close(latest.selected!.id); });
    expect(latest.tabs).toEqual([]);
    expect(latest.selected).toBeUndefined();
    expect(localStorage.getItem(PINNED_SESSIONS_KEY)).toBeNull();
  });

  it("caps pinned tabs at 3 by replacing the earliest, and deduplicates re-pins", async () => {
    const all = [parent, s2, s3, s4, s5];
    await mount(emptyHost(), all);

    await act(async () => { latest.pin(s2.key); });
    await act(async () => { latest.pin(s3.key); });
    await act(async () => { latest.pin(s4.key); });
    expect(latest.pinned).toEqual([s2.key, s3.key, s4.key]);

    // Re-pinning an existing one selects it without changing order or evicting.
    await act(async () => { latest.pin(s3.key); });
    expect(latest.pinned).toEqual([s2.key, s3.key, s4.key]);
    expect(latest.selected?.pinned).toBe(s3.key);

    // Pinning a 4th replaces the earliest (s2).
    await act(async () => { latest.pin(s5.key); });
    expect(latest.pinned).toEqual([s3.key, s4.key, s5.key]);
    expect(latest.selected?.pinned).toBe(s5.key);
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s3.key, s4.key, s5.key]);
  });

  it("restores persisted pins, drops missing sessions once loaded, and waits while unloaded", async () => {
    localStorage.setItem(PINNED_SESSIONS_KEY, JSON.stringify([s2.key, "dev1:claude:gone", "bad-key", s3.key]));

    // Before the snapshot loads, persisted pins are preserved without wiping storage.
    await mount(emptyHost(), [], { options: { sessionsLoaded: false } });
    expect(latest.tabs).toEqual([]);
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s2.key, "dev1:claude:gone", "bad-key", s3.key]);

    // Once sessions load, missing sessions are discarded from state and storage.
    await mount(emptyHost(), [parent, s2, s3], { options: { sessionsLoaded: true } });
    expect(latest.pinned).toEqual([s2.key, s3.key]);
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([s2.key, s3.key]);
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s2.key, s3.key]);
  });

  it("hides a pinned tab while its session is active in the main pane, and hides all when disabled", async () => {
    const all = [parent, s2, s3];
    await mount(emptyHost(), all);
    await act(async () => { latest.pin(s2.key); });
    await act(async () => { latest.pin(s3.key); });
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([s2.key, s3.key]);

    // Opening s3 in the main pane hides s3's pinned tab without removing it from storage.
    await mount(emptyHost(), all, { parent: s3.key });
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([s2.key]);
    expect(latest.selected).toBeUndefined();
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s2.key, s3.key]);

    // Returning to parent shows both again and restores selection on s3.
    await mount(emptyHost(), all, { parent: parent.key });
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([s2.key, s3.key]);
    expect(latest.selected?.pinned).toBe(s3.key);

    // On narrow viewports (pinnedEnabled: false), pinned tabs are hidden without clearing storage.
    await mount(emptyHost(), all, { parent: parent.key, options: { pinnedEnabled: false } });
    expect(latest.tabs).toEqual([]);
    expect(latest.selected).toBeUndefined();
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([s2.key, s3.key]);
  });

  it("follows a pinned session key promotion via changeSession", async () => {
    const promoted = session({ nativeId: "s2-new", title: "二号任务" });
    await mount(emptyHost(), [parent, s2, promoted]);
    await act(async () => { latest.pin(s2.key); });
    await act(async () => { latest.changeSession(promoted.key); });
    expect(latest.pinned).toEqual([promoted.key]);
    expect(latest.selected?.pinned).toBe(promoted.key);
    expect(latest.session?.key).toBe(promoted.key);
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([promoted.key]);
  });

  it("isolates pinned sessions per accountScope and updates non-active pinned keys via rekeyPinned (#20)", async () => {
    const promoted = session({ nativeId: "s2-promoted", title: "二号继续" });
    await mount(emptyHost(), [parent, s2, s3, promoted], { options: { storageScope: "acct-a" } });
    await act(async () => { latest.pin(s2.key); });
    await act(async () => { latest.pin(s3.key); });
    // Active tab is s3; rekeying s2 (inactive pinned tab!) still updates s2 in pinned and storage.
    await act(async () => { latest.rekeyPinned(s2.key, promoted.key); });
    expect(latest.pinned).toEqual([promoted.key, s3.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-a"))!)).toEqual([promoted.key, s3.key]);

    // Switching to acct-b with different sessions never wipes acct-a's persisted pins.
    const other = session({ nativeId: "s-other", title: "B 账号会话" });
    await mount(emptyHost(), [other], { parent: other.key, options: { storageScope: "acct-b", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-a"))!)).toEqual([promoted.key, s3.key]);
  });

  it("keeps a rekeyed pinned session across unrelated sessions refreshes before the new key appears", async () => {
    const promoted = session({ nativeId: "s2-promoted-pending", title: "二号续接" });
    await mount(emptyHost(), [parent, s2, s3], { options: { storageScope: "acct-a", sessionsLoaded: true } });
    await act(async () => { latest.pin(s2.key); });
    await act(async () => { latest.pin(s3.key); });

    // Rekey s2 before promoted appears in sessions, then trigger unrelated refreshes (including a transient omission).
    await act(async () => { latest.rekeyPinned(s2.key, promoted.key); });
    await mount(emptyHost(), [parent, s2, s3, s4], { options: { storageScope: "acct-a", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([promoted.key, s3.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-a"))!)).toEqual([promoted.key, s3.key]);
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([s3.key]);

    // Incremental refreshes only hide absent keys in the display layer without wiping persisted pins.
    await mount(emptyHost(), [parent, s4], { options: { storageScope: "acct-a", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([promoted.key, s3.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-a"))!)).toEqual([promoted.key, s3.key]);
    expect(latest.tabs).toEqual([]);

    // Once the promoted session arrives in sessions, its pinned tab reappears.
    await mount(emptyHost(), [parent, promoted, s3], { options: { storageScope: "acct-a", sessionsLoaded: true } });
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([promoted.key, s3.key]);
  });

  it("evicts a pin that is no longer listed before a live one when pinning at capacity", async () => {
    await mount(emptyHost(), [parent, s2, s3, s4, s5], { options: { storageScope: "acct-a", sessionsLoaded: true } });
    await act(async () => { latest.pin(s2.key); });
    await act(async () => { latest.pin(s3.key); });
    await act(async () => { latest.pin(s4.key); });
    // s2 drops out of the list after the first load; persisted pins keep it until a new pin needs the slot.
    await mount(emptyHost(), [parent, s3, s4, s5], { options: { storageScope: "acct-a", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([s2.key, s3.key, s4.key]);
    await act(async () => { latest.pin(s5.key); });
    expect(latest.pinned).toEqual([s3.key, s4.key, s5.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-a"))!)).toEqual([s3.key, s4.key, s5.key]);
  });

  it("preserves account A legacy pins when account B logs in first, and recovers them when A logs in", async () => {
    const a1 = session({ nativeId: "acct-a-1", title: "A1" });
    const a2 = session({ nativeId: "acct-a-2", title: "A2" });
    const b1 = session({ nativeId: "acct-b-1", title: "B1" });
    localStorage.setItem(PINNED_SESSIONS_KEY, JSON.stringify([a1.key, a2.key]));

    // Account B loads before account A: neither unloaded nor loaded state touches A's legacy pins.
    await mount(emptyHost(), [], { parent: null, options: { storageScope: "acct-b", sessionsLoaded: false } });
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([a1.key, a2.key]);
    await mount(emptyHost(), [b1], { parent: b1.key, options: { storageScope: "acct-b", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([]);
    expect(localStorage.getItem(pinnedStorageKey("acct-b"))).toBeNull();
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([a1.key, a2.key]);

    // Switching to account A recovers both legacy pins and removes the now-empty legacy key.
    await mount(emptyHost(), [a1, a2], { parent: a1.key, options: { storageScope: "acct-a", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([a1.key, a2.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-a"))!)).toEqual([a1.key, a2.key]);
    expect(localStorage.getItem(PINNED_SESSIONS_KEY)).toBeNull();
  });

  it("splits mixed legacy pins per account and merges into existing scoped pins without overwriting", async () => {
    const a1 = session({ nativeId: "mix-a-1", title: "MA1" });
    const a2 = session({ nativeId: "mix-a-2", title: "MA2" });
    const a3 = session({ nativeId: "mix-a-3", title: "MA3" });
    const b1 = session({ nativeId: "mix-b-1", title: "MB1" });
    localStorage.setItem(PINNED_SESSIONS_KEY, JSON.stringify([a1.key, b1.key, a2.key]));
    localStorage.setItem(pinnedStorageKey("acct-a"), JSON.stringify([a3.key]));

    // Account B claims only b1, leaving a1/a2 in the legacy key.
    await mount(emptyHost(), [b1], { parent: null, options: { storageScope: "acct-b", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([b1.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-b"))!)).toEqual([b1.key]);
    expect(JSON.parse(localStorage.getItem(PINNED_SESSIONS_KEY)!)).toEqual([a1.key, a2.key]);

    // Account A claims a1/a2, merges with existing scoped a3 instead of overwriting, and deletes the empty legacy key.
    await mount(emptyHost(), [a1, a2, a3], { parent: null, options: { storageScope: "acct-a", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([a1.key, a2.key, a3.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-a"))!)).toEqual([a1.key, a2.key, a3.key]);
    expect(localStorage.getItem(PINNED_SESSIONS_KEY)).toBeNull();
  });

  it("does not wipe acct-b persisted pins when switching storageScope while sessions still belong to acct-a", async () => {
    const a1 = session({ nativeId: "scope-a-1", title: "A会话" });
    const b1 = session({ nativeId: "scope-b-1", title: "B会话1" });
    const b2 = session({ nativeId: "scope-b-2", title: "B会话2" });
    localStorage.setItem(pinnedStorageKey("acct-a"), JSON.stringify([a1.key]));
    localStorage.setItem(pinnedStorageKey("acct-b"), JSON.stringify([b1.key, "dev1:claude:b-gone"]));

    await mount(emptyHost(), [a1], { parent: a1.key, options: { storageScope: "acct-a", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([a1.key]);

    // Switch storageScope to acct-b while sessions still contain acct-a's list and sessionsLoaded is still true.
    await mount(emptyHost(), [a1], { parent: a1.key, options: { storageScope: "acct-b", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([b1.key, "dev1:claude:b-gone"]);
    expect(latest.tabs).toEqual([]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-b"))!)).toEqual([b1.key, "dev1:claude:b-gone"]);

    // Another render still holding acct-a's session keys also does not wipe acct-b.
    await mount(emptyHost(), [a1], { parent: null, options: { storageScope: "acct-b", sessionsLoaded: true } });
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-b"))!)).toEqual([b1.key, "dev1:claude:b-gone"]);

    // Once acct-b's sessions actually arrive, initial prune drops only missing b-gone and keeps b1.
    await mount(emptyHost(), [b1, b2], { parent: b2.key, options: { storageScope: "acct-b", sessionsLoaded: true } });
    expect(latest.pinned).toEqual([b1.key]);
    expect(latest.tabs.map((tab) => tab.pinned)).toEqual([b1.key]);
    expect(JSON.parse(localStorage.getItem(pinnedStorageKey("acct-b"))!)).toEqual([b1.key]);
  });
});
