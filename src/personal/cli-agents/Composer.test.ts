// @vitest-environment happy-dom
// The message box for a session that runs on the computer outside nex_bot's terminals.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CliApiError, UncertainSendError } from "./api";
import { localCacheScope } from "../local-content-cache";

const uploadAttachment = vi.hoisted(() => vi.fn(async () => ({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000000" })));
const fetchSkills = vi.hoisted(() => vi.fn(async () => [
  { name: "agent-reach", description: "全网调研" },
  { name: "archive", description: "整理归档" },
]));
const fetchModels = vi.hoisted(() => vi.fn(async () => ({
  models: [] as Array<{ id: string; label: string; efforts?: string[] }>,
  current: undefined as string | undefined,
  currentEffort: undefined as string | undefined,
})));
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), uploadAttachment, fetchSkills, fetchModels }));
const layout = vi.hoisted(() => ({ compact: false }));
const photoBridge = vi.hoisted(() => ({ current: undefined as Partial<NonNullable<typeof import("../api").desktop>> | undefined }));
vi.mock("../api", async (original) => {
  const api = await original<typeof import("../api")>();
  return { ...api, get desktop() { return photoBridge.current ?? api.desktop; } };
});
vi.mock("../components/use-compact-composer", () => ({ useCompactComposer: () => layout.compact }));
import { Composer, deliveryNote, HELD_NOTE, NATIVE_QUEUED_NOTE, WAITING_NOTE } from "./Composer";
import { session } from "./fixtures";
import { CliStream } from "./stream";

let root: Root;
let container: HTMLDivElement;

const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
const area = () => container.querySelector<HTMLTextAreaElement>("textarea")!;
const note = () => container.querySelector("[data-testid=cli-composer-note]")?.textContent;
const sendButton = () => container.querySelector<HTMLButtonElement>("button[aria-label=发送]")!;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  fetchModels.mockReset().mockResolvedValue({ models: [], current: undefined, currentEffort: undefined });
  // the model menu is a popover; the test DOM has no popover API
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  layout.compact = false;
  photoBridge.current = undefined;
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function show(row = session({ nativeId: "outside", liveIn: "terminal", terminal: undefined, sendVia: "inbox" }), onSend: (text: string) => Promise<unknown> = async () => ({ turn: 0 })) {
  await act(async () => { root.render(createElement(Composer, { session: row, onSend, onInterrupt: async () => ({}) })); });
}

async function type(value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setter.call(area(), value);
    area().dispatchEvent(new Event("input", { bubbles: true }));
  });
}

const submit = async () => { await act(async () => { sendButton().click(); }); await flush(); };

describe("main pane draft presence", () => {
  const post = vi.fn(async (_url: RequestInfo | URL, _init?: RequestInit) => new Response('{"ok":true}'));
  const reports = () => post.mock.calls.filter(([url, init]) => url === "/api/cli-agents/draft" && init?.method === "POST")
    .map(([, init]) => JSON.parse(String(init?.body)));
  const render = (nativeId: string, draftStream?: CliStream) => act(async () => {
    root.render(createElement(Composer, {
      session: session({ nativeId }), draftStream, onSend: async () => ({}), onInterrupt: async () => ({}),
    }));
  });
  beforeEach(() => {
    post.mockClear();
    vi.stubGlobal("fetch", post);
  });
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); });

  it("renews nonempty text every 10s, throttles rapid edits and releases on clear or send", async () => {
    const stream = new CliStream();
    vi.spyOn(stream, "isOpen", "get").mockReturnValue(true);
    const key = session({ nativeId: "draft-presence" }).key;
    const start = { key, active: true }, stop = { key, active: false };
    await render("draft-presence", stream);
    vi.useFakeTimers();
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    expect(reports()).toEqual([]);
    await type("草");
    await advance(5_000);
    await type("草稿");
    await advance(4_999);
    expect(reports()).toEqual([start]);
    await advance(1);
    expect(reports()).toEqual([start, start]);
    await type("");
    expect(reports()).toEqual([start, start, stop]);
    await type("下一条");
    await advance(9_999);
    expect(reports()).toEqual([start, start, stop]);
    await advance(1);
    expect(reports()).toEqual([start, start, stop, start]);
    await act(async () => { sendButton().click(); });
    await advance(20_000);
    expect(reports()).toEqual([start, start, stop, start, stop]);
    expect(area().value).toBe("");
  });

  it("clears the old key on switch and the current key on unmount, without posting the previous text for the new key", async () => {
    const stream = new CliStream();
    vi.spyOn(stream, "isOpen", "get").mockReturnValue(true);
    const first = session({ nativeId: "draft-first" }).key, second = session({ nativeId: "draft-second" }).key;
    await render("draft-first", stream);
    await type("第一条");
    await render("draft-second", stream);
    expect(reports()).toEqual([{ key: first, active: true }, { key: first, active: false }]);
    expect(area().value).toBe("");
    await type("第二条");
    await act(async () => root.render(null));
    expect(reports().slice(2)).toEqual([{ key: second, active: true }, { key: second, active: false }]);
  });

  it("stays silent by default, offline and on pending launches, and ignores a failed draft post", async () => {
    const stream = new CliStream();
    await render("draft-default");
    await type("默认");
    await render("draft-offline", stream);
    await type("离线");
    vi.spyOn(stream, "isOpen", "get").mockReturnValue(true);
    await render("launch-draft", stream);
    await type("启动中");
    expect(reports()).toEqual([]);
    await render("draft-online", stream);
    post.mockRejectedValueOnce(new Error("offline"));
    await type("继续");
    expect(reports()).toEqual([{ key: session({ nativeId: "draft-online" }).key, active: true }]);
    expect(container.querySelector('[role="alert"]')).toBeNull();
    await type("");
  });
});

it.each(["codex", "claude"] as const)("finds a %s skill by partial name and description and keeps the pending draft", async engine => {
  const row = session({ nativeId: "pick-skill", engine, liveIn: "terminal", terminal: undefined, sendVia: engine === "claude" ? "inbox" : "daemon" });
  const onSend = vi.fn(async () => ({}));
  await act(async () => root.render(createElement(Composer, { session: row, features: ["skills"], onSend, onInterrupt: async () => ({}) })));
  await type("分析这个项目");
  await act(async () => container.querySelector<HTMLButtonElement>("[aria-label=添加]")!.click());
  await act(async () => [...container.querySelectorAll("button")].find(button => button.textContent === "技能")!.click());
  const search = container.querySelector<HTMLInputElement>("[aria-label=搜索技能]")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "agrc 调研");
    search.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const rows = container.querySelectorAll<HTMLButtonElement>("[data-skill-result]");
  expect(rows).toHaveLength(1);
  await act(async () => rows[0]!.click());
  expect(area().value).toBe("分析这个项目");
  expect(onSend).not.toHaveBeenCalled();
  await submit();
  const invocation = engine === "codex" ? "$agent-reach" : "请调用 Skill 工具使用「agent-reach」技能。";
  expect(onSend).toHaveBeenCalledWith(invocation + "\n\n分析这个项目");
});

it("lists only discovered rows, ranks commands like skills and never submits a selection", async () => {
  const onSend = vi.fn(async () => ({}));
  const onCompact = vi.fn(async () => true);
  const command = { name: "compare", description: "比较改动", kind: "command" };
  fetchSkills.mockResolvedValueOnce([{ name: "agent", description: "比较" }, command]);
  await act(async () => root.render(createElement(Composer, {
    session: session({ nativeId: "command-picker" }), features: ["compact", "skills"],
    onCompact, onSend, onInterrupt: async () => ({}),
  })));
  await type("/");
  expect([...container.querySelectorAll("[data-skill-result] strong")].map(row => row.textContent)).toEqual(["agent", "compare"]);
  expect(container.textContent).not.toContain("终端");
  const down = () => new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true });
  await act(async () => { area().dispatchEvent(down()); });
  expect(document.activeElement).toBe(container.querySelector('[data-skill-result="agent"]'));
  await act(async () => { document.activeElement!.dispatchEvent(down()); });
  expect(document.activeElement).toBe(container.querySelector('[data-skill-result="compare"]'));
  await act(async () => { area().focus(); });
  await type("/com");
  await act(async () => { area().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
  expect(area().value).toBe("/compare ");
  expect(onCompact).not.toHaveBeenCalled();
  expect(onSend).not.toHaveBeenCalled();
});

it("selects a session command immediately while skills load without switching panes or sending", async () => {
  const onSend = vi.fn(async () => ({}));
  const onCompact = vi.fn(async () => true);
  const commands = [{ name: "compact", description: "压缩上下文" }, { name: "model", description: "切换模型" }];
  fetchSkills.mockReturnValueOnce(new Promise(() => {}));
  await act(async () => root.render(createElement(Composer, {
    session: session({ nativeId: "immediate-commands", commands }), features: ["compact", "skills"],
    onCompact, onSend, onInterrupt: async () => ({}),
  })));
  await type("/com");
  expect(container.querySelector("[data-skill-result] strong")?.textContent).toBe("compact");
  expect(container.querySelector(".skill-picker")?.textContent).not.toContain("终端");
  await act(async () => { area().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
  expect(area().value).toBe("/compact ");
  expect(onCompact).not.toHaveBeenCalled();
  expect(onSend).not.toHaveBeenCalled();
  await submit();
  expect(onCompact).toHaveBeenCalledWith(undefined);
  expect(onSend).not.toHaveBeenCalled();
});

it.each(["claude", "codex", "pi"] as const)("retains the protected transport for explicitly typed /compact on %s", async engine => {
  const onCompact = vi.fn(async () => true);
  const onSend = vi.fn(async () => ({}));
  await act(async () => root.render(createElement(Composer, {
    session: session({ engine, nativeId: "compact-explicit", commands: [{ name: "compact", description: "压缩上下文" }] }), features: ["compact", "skills"],
    onCompact, onSend, onInterrupt: async () => ({}),
  })));
  await type("/compact");
  expect(container.querySelector("[data-skill-result] strong")?.textContent).toBe("compact");
  await submit();
  expect(onCompact).toHaveBeenCalledWith(undefined);
  await type("/compact 保留接口约定");
  await submit();
  expect(onCompact).toHaveBeenCalledTimes(engine === "codex" ? 1 : 2);
  expect(area().value).toBe(engine === "codex" ? "/compact 保留接口约定" : "");
  expect(onSend).not.toHaveBeenCalled();
  await type("");
});

it("keeps notes and draft independent of the context button and refuses a mixed /compact", async () => {
  const notes = [{ id: "note", message: "turn", start: 0, end: 4, quote: "片段", body: "批注", num: 1 }];
  const onNotes = vi.fn();
  const onCompact = vi.fn(async () => true);
  const onSend = vi.fn(async () => ({}));
  await act(async () => root.render(createElement(Composer, {
    session: session({ nativeId: "compact-notes" }), features: ["compact"], notes, onNotes, onCompact, onSend, onInterrupt: async () => ({}),
  })));
  await type("草稿内容");
  await act(async () => container.querySelector<HTMLButtonElement>("[aria-label=上下文用量]")!.click());
  await act(async () => container.querySelector<HTMLButtonElement>(".na-ctx-compact")!.click());
  expect(onCompact).toHaveBeenCalledWith();
  expect(area().value).toBe("草稿内容");
  await type("/compact");
  await submit();
  expect(onCompact).toHaveBeenCalledTimes(1);
  expect(onNotes).not.toHaveBeenCalled();
  expect(onSend).not.toHaveBeenCalled();
  expect(area().value).toBe("/compact");
  await type("");
});

it("clears pending annotations from the open list and keeps the message draft", async () => {
  const pending = [{ id: "note", message: "turn", start: 0, end: 4, quote: "原文片段", body: "批注", num: 1 }];
  const onNotes = vi.fn();
  const onSend = vi.fn(async () => ({}));
  await act(async () => root.render(createElement(Composer, {
    session: session({ nativeId: "annotation-chip" }), notes: pending, onNotes, onSend, onInterrupt: async () => ({}),
  })));
  await type("保留这条草稿");
  await act(async () => container.querySelector<HTMLButtonElement>(".na-notes-chip-toggle")!.click());
  await act(async () => container.querySelector<HTMLElement>(".na-note-quote")!.click());
  expect(container.querySelector(".na-compose-pop[data-panel=notes]")).not.toBeNull();
  await act(async () => container.querySelector<HTMLElement>(".na-notes-chip")!.click());
  expect(container.querySelector(".na-compose-pop[data-panel=notes]")).toBeNull();
  expect(onNotes).not.toHaveBeenCalled();
  await act(async () => container.querySelector<HTMLButtonElement>(".na-notes-chip-toggle")!.click());
  await act(async () => container.querySelector<HTMLButtonElement>("button[aria-label=清除待发送注释]")!.click());
  expect(onNotes).toHaveBeenCalledWith([]);
  expect(container.querySelector(".na-compose-pop[data-panel=notes]")).toBeNull();
  expect(area().value).toBe("保留这条草稿");
  expect(onSend).not.toHaveBeenCalled();
});

describe("what a send says about a session on the computer", () => {
  it("builds the line from the result", () => {
    expect(deliveryNote({ turn: 0, delivery: "unconfirmed" })).toBe("");
    expect(deliveryNote({ turn: 0, delivery: "unconfirmed", waiting: true })).toBe(WAITING_NOTE);
    expect(deliveryNote({ turn: 0, waiting: true })).toBe(WAITING_NOTE);
    expect(deliveryNote({ turn: 0, delivery: "confirmed" })).toBe("");
    // an idle Claude on the computer that did not take it in is holding it for approval there
    expect(deliveryNote({ turn: 0, delivery: "unconfirmed", held: true })).toBe(HELD_NOTE);
    expect(deliveryNote({ turn: 0, delivery: "unconfirmed", nativeQueued: true })).toBe(NATIVE_QUEUED_NOTE);
    expect(deliveryNote(undefined)).toBe("");
  });
});

describe("composer for a session outside nex_bot's terminals", () => {
  it("takes a message without redundant resting copy, with no interrupt", async () => {
    await show(session({ nativeId: "o1", liveIn: "desktop", terminal: undefined, state: "running", sendVia: "inbox" }));
    expect(area()).not.toBeNull();
    expect(note()).toBeUndefined();
    expect(container.querySelector("button[aria-label=中断]")).toBeNull();
  });

  it("keeps both send IDs on an unchanged retry and drops them when the user edits", async () => {
    const row = session({ nativeId: "retry-timeout", state: "idle" });
    const retry = { key: row.key, text: "继续", scope: localCacheScope(), options: { delivery: "send" as const, clientMessageId: "c1", requestId: "r1" } };
    const onSend = vi.fn().mockRejectedValueOnce(new UncertainSendError(408, retry))
      .mockRejectedValueOnce(new UncertainSendError(408, retry)).mockResolvedValue({ turn: 1 });
    await show(row, onSend);
    await type("继续");
    await submit();
    expect(area().value).toBe("继续");
    await submit();
    expect(onSend).toHaveBeenNthCalledWith(2, "继续", "send", retry);
    await type("换个任务");
    await submit();
    expect(onSend).toHaveBeenNthCalledWith(3, "换个任务");
  });

  it("sends, then reports a delivery it could not confirm", async () => {
    const onSend = vi.fn(async () => ({ turn: 0, started: false, delivery: "unconfirmed" }));
    await show(undefined, onSend);
    await type("  继续  ");
    expect(sendButton().disabled).toBe(false);
    await submit();
    expect(onSend).toHaveBeenCalledWith("继续");
    expect(area().value).toBe("");
    expect(note()).toBeUndefined();
    await type("下一条");
    expect(note()).toBeUndefined();
  });

  it("keeps the next draft when a pending send finishes", async () => {
    let finish!:()=>void;
    await show(session({nativeId:"pending-draft"}),()=>new Promise<void>(resolve=>{finish=resolve}));
    await type("第一条");
    await submit();
    expect(sendButton().disabled).toBe(true);
    await type("下一条草稿");
    await act(async()=>finish());
    expect(area().value).toBe("下一条草稿");
    expect(sendButton().disabled).toBe(false);
  });

  it("only collapses the floating composer after a send that needs nothing more, with no newer edit", async () => {
    let finish!: () => void;
    const onSend = vi.fn(async (): Promise<unknown> => ({ delivery: "confirmed" }))
      .mockResolvedValueOnce({ delivery: "unconfirmed", held: true })
      .mockImplementationOnce(() => new Promise<void>(resolve => { finish = resolve; }));
    const onFloatSent = vi.fn();
    await act(async () => root.render(createElement(Composer, {
      session: session({ nativeId: "float-send" }), onSend, onFloatSent, onInterrupt: async () => ({}),
    })));
    await type("请确认");
    await submit();
    expect(note()).toBe(HELD_NOTE);
    expect(onFloatSent).not.toHaveBeenCalled();
    await type("第一条");
    await submit();
    await type("下一条");
    await act(async () => finish());
    expect(area().value).toBe("下一条");
    expect(onFloatSent).not.toHaveBeenCalled();
    await submit();
    expect(onFloatSent).toHaveBeenCalledTimes(1);
  });

  it("restores a failed floating send in its original session even after switching", async () => {
    let fail!: (error: Error) => void;
    const onSend = () => new Promise<void>((_resolve, reject) => { fail = reject; });
    const onFloatSent = vi.fn();
    const select = async (id: string) => act(async () => root.render(createElement(Composer, {
      key: id, session: session({ nativeId: id }), onSend, onFloatSent, onInterrupt: async () => ({}),
    })));
    await select("float-a");
    await type("请继续");
    await submit();
    await select("float-b");
    await type("另一份草稿");
    await act(async () => fail(new CliApiError("发送失败", "invalid", 400, "发送失败")));
    expect(area().value).toBe("另一份草稿");
    await select("float-a");
    expect(area().value).toBe("请继续");
    expect(container.querySelector("[role=alert]")?.textContent).toBe("发送失败");
    expect(onFloatSent).not.toHaveBeenCalled();
  });

  it("tells a waiting session when its answer will be read", async () => {
    await show(undefined, async () => ({ turn: 0, delivery: "unconfirmed", waiting: true }));
    await type("选 2");
    await submit();
    expect(note()).toBe(WAITING_NOTE);
  });

  it("says nothing extra for a confirmed delivery", async () => {
    await show(undefined, async () => ({ turn: 0, delivery: "confirmed" }));
    await type("好");
    await submit();
    expect(note()).toBeUndefined();
  });

  it("keeps the text and shows the reason when the send is refused", async () => {
    await show(undefined, async () => { throw new CliApiError("x", "invalid", 400, "不能发送斜杠命令"); });
    await type("/clear");
    await submit();
    expect(area().value).toBe("/clear");
    expect(container.querySelector("[role=alert]")?.textContent).toBe("不能发送斜杠命令");
    expect(note()).toBeUndefined();
  });

  it.each([
    session({ nativeId: "agy-desktop", engine: "agy", state: "idle", liveIn: "desktop", terminal: undefined }),
    session({ nativeId: "codex-desktop", engine: "codex", state: "idle", liveIn: "desktop", terminal: undefined }),
    session({ nativeId: "claude-desktop", engine: "claude", state: "idle", liveIn: "desktop", terminal: undefined }),
    session({ nativeId: "codex-term", engine: "codex", state: "running", liveIn: "terminal", terminal: undefined }),
    session({ nativeId: "offline", online: false, state: "running" }),
    session({ nativeId: "unknown", state: "stopped", writerUnknown: true }),
  ])("renders no fork-takeover prompt, attempts to send an editable draft, and displays a rejection only afterward ($nativeId)", async row => {
    const error = "设备返回的发送失败原因";
    const onSend = vi.fn(async () => ({})).mockRejectedValueOnce(new CliApiError(error, "not_in_terminal", 409, error));
    await show(row, onSend);
    const input = area();
    await type("保留这条草稿");
    expect(input.readOnly).toBe(false);
    expect(container.querySelector(".na-takeover-bar")).toBeNull();
    expect(container.textContent).not.toContain("分叉接管");
    expect(container.querySelector("[role=alert], .cli-composer-note")).toBeNull();
    expect(sendButton().disabled).toBe(false);
    expect(onSend).not.toHaveBeenCalled();
    await submit();
    expect(onSend).toHaveBeenCalledWith("保留这条草稿");
    expect(container.querySelector("[role=alert]")?.textContent).toBe(error);
    expect(input.value).toBe("保留这条草稿");

    await show({ ...row, online: true, state: "idle", liveIn: "nexbot", terminal: session().terminal }, onSend);
    expect(area()).toBe(input);
    expect(input.value).toBe("保留这条草稿");
    expect(sendButton().disabled).toBe(false);
    await submit();
    expect(onSend).toHaveBeenCalledTimes(2);
    expect(container.querySelector("[role=alert]")).toBeNull();
  });
});

describe("images", () => {
  const paste = async (file: File) => {
    await act(async () => {
      const event = new Event("paste", { bubbles: true, cancelable: true }) as Event & { clipboardData: unknown };
      event.clipboardData = { items: [{ kind: "file", type: file.type, getAsFile: () => file }], files: [file] };
      area().dispatchEvent(event);
    });
  };
  const png = () => new File([new Uint8Array([137, 80, 78, 71])], "shot.png", { type: "image/png" });

  it.each(["recent", "gallery", "camera"])("keeps an Android %s photo in the draft until explicit send", async (source) => {
    const photos = [{ name: "shot.png", mime: "image/png", base64: "iVBORw==" }];
    photoBridge.current = {
      platform: "android",
      recentPhotos: async () => ({
        permission: "granted", items: [{ id: "1", name: "shot.png", mime: "image/png", width: 1, height: 1, size: 4, thumbUrl: "/thumb" }],
      }),
      readPhotos: async () => photos,
      pickGalleryPhotos: async () => photos,
      takePhoto: async () => photos,
    };
    const onSend = vi.fn(async (_text: string) => ({ turn: 1 }));
    const row = session({ nativeId: "photo-draft-" + source });
    uploadAttachment.mockClear();
    await show(row, onSend);
    const click = (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
    await click(".na-photo-trigger");
    if (source === "recent") {
      await click(".photo-tray-tile");
      await click(".photo-tray-confirm");
    } else {
      await click(source === "camera" ? 'button[aria-label="拍照"]' : 'button[aria-label="系统相册"]');
    }
    expect(container.querySelector(".photo-tray")).toBeNull();
    expect(container.querySelector(".na-file-chip[data-image]")).not.toBeNull();
    expect(uploadAttachment).not.toHaveBeenCalled();
    expect(onSend).not.toHaveBeenCalled();
    await type("请看图片");
    await submit();
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(onSend.mock.calls[0][0]).toContain("请看图片\n\n![shot.png]");
  });

  it("sends a pasted screenshot as a private Core link", async () => {
    const onSend = vi.fn(async (_text: string) => ({ turn: 1 }));
    const row = session({ nativeId: "s1" });
    await act(async () => { root.render(createElement(Composer, { session: row, onSend, onInterrupt: async () => ({}), features: ["attach"] })); });
    await paste(png());
    for (let i = 0; i < 20 && !container.querySelector(".na-file-thumb"); i++) await flush();
    expect(container.querySelector<HTMLImageElement>(".na-file-chip[data-image] img.na-file-thumb")?.src).toMatch(/^(?:blob:|data:image\/png;base64,)/);
    await type("看看这个报错");
    await submit();
    expect(uploadAttachment).toHaveBeenCalledWith(row.key, expect.objectContaining({ name: "shot.png" }));
    expect(onSend.mock.calls[0][0]).toBe("看看这个报错\n\n![shot.png](/api/cli-agents/images/12345678-0000-4000-8000-000000000000)");
  });

  it("echoes the caption and attachment before upload completes and sends only once", async () => {
    let finish!: (value: { path: string }) => void;
    uploadAttachment.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const preview = vi.fn(), onSend = vi.fn(async () => ({}));
    await act(async () => { root.render(createElement(Composer, { session: session({ nativeId: "upload-delay" }), onSend, onUploadPreview: preview, onInterrupt: async () => ({}) })); });
    await paste(png()); await type("查一下"); await submit();
    expect(preview).toHaveBeenCalledWith({ text: "查一下", images: [expect.objectContaining({ name: "shot.png" })] });
    expect(onSend).not.toHaveBeenCalled();
    await type("下一条");
    expect(sendButton().disabled).toBe(true);
    await act(async () => finish({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000000" }));
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(area().value).toBe("下一条");
    expect(preview).toHaveBeenLastCalledWith(null);
  });

  it("removes the local bubble and restores the unsent image on upload failure", async () => {
    uploadAttachment.mockRejectedValueOnce(new CliApiError("upload", "invalid", 400, "图片上传失败"));
    const onSend = vi.fn(), preview = vi.fn();
    await act(async () => { root.render(createElement(Composer, { session: session({ nativeId: "upload-failure" }), onSend, onUploadPreview: preview, onInterrupt: async () => ({}) })); });
    await paste(png()); await type("这张图"); await submit();
    expect(onSend).not.toHaveBeenCalled();
    expect(preview).toHaveBeenLastCalledWith(null);
    expect(area().value).toBe("这张图");
    expect(container.querySelector(".na-file-chip[data-image]")).not.toBeNull();
    expect(container.textContent).toContain("图片上传失败");
  });

  it("sends an image even when the execution device cannot upload files", async () => {
    const onSend = vi.fn(async (_text: string) => ({ turn: 1 }));
    await act(async () => { root.render(createElement(Composer, { session: session({ nativeId: "s2" }), onSend, onInterrupt: async () => ({}), features: [] })); });
    await paste(png());
    expect(container.querySelector(".na-file-chip")).toBeTruthy();
    await submit();
    expect(onSend.mock.calls[0][0]).toBe("![shot.png](/api/cli-agents/images/12345678-0000-4000-8000-000000000000)");
  });

  it("sends a pasted video as a private Core link with video preview label", async () => {
    const onSend = vi.fn(async (_text: string) => ({ turn: 1 }));
    const preview = vi.fn();
    const row = session({ nativeId: "s-video" });
    const video = new File([new Uint8Array([0, 0, 0, 16, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d])], "demo.mp4", { type: "video/mp4" });
    await act(async () => { root.render(createElement(Composer, { session: row, onSend, onUploadPreview: preview, onInterrupt: async () => ({}), features: [] })); });
    await paste(video);
    expect(container.querySelector(".na-file-chip[data-video]")).toBeTruthy();
    await type("看看录屏");
    await submit();
    expect(preview).toHaveBeenCalledWith({ text: "看看录屏\n视频：demo.mp4", images: [] });
    expect(uploadAttachment).toHaveBeenCalledWith(row.key, expect.objectContaining({ name: "demo.mp4" }));
    expect(onSend.mock.calls[0][0]).toBe("看看录屏\n\n![demo.mp4](/api/cli-agents/images/12345678-0000-4000-8000-000000000000)");
  });

  it("attaches screenshots pasted via Electron desktop onClipboardImage and skips when focus is in another input or terminal", async () => {
    let listener: ((image: { name: string; type: string; bytes: Uint8Array }) => void) | undefined;
    const unsubscribe = vi.fn();
    (window as unknown as { nex?: { onClipboardImage?: (cb: (image: { name: string; type: string; bytes: Uint8Array }) => void) => () => void } }).nex = {
      onClipboardImage: (cb) => { listener = cb; return unsubscribe; },
    };
    try {
      const onSend = vi.fn(async (_text: string) => ({ turn: 1 }));
      await act(async () => { root.render(createElement(Composer, { session: session({ nativeId: "s-ipc" }), onSend, onInterrupt: async () => ({}), features: ["attach"] })); });
      expect(listener).toBeTypeOf("function");

      // Focus inside another textarea or terminal must NOT attach to this composer.
      const other = document.createElement("textarea");
      document.body.append(other);
      other.focus();
      await act(async () => { listener!({ name: "skip.png", type: "image/png", bytes: new Uint8Array([137, 80, 78, 71]) }); });
      expect(container.querySelector(".na-file-chip")).toBeNull();
      other.remove();

      // Focus inside the composer attaches the screenshot cleanly.
      area().focus();
      await act(async () => { listener!({ name: "clip.png", type: "image/png", bytes: new Uint8Array([137, 80, 78, 71]) }); });
      expect(container.querySelector(".na-file-chip[data-image]")).toBeTruthy();
      await submit();
      expect(onSend.mock.calls[0][0]).toBe("![clip.png](/api/cli-agents/images/12345678-0000-4000-8000-000000000000)");
    } finally {
      delete (window as unknown as { nex?: unknown }).nex;
    }
  });
});

describe("the toolbar under the message", () => {
  const actionLabels = () => [...container.querySelectorAll(".cli-composer-actions button")].map((entry) => entry.getAttribute("aria-label"));
  const press = async (target: Element) => { await act(async () => { target.dispatchEvent(new Event("pointerdown", { bubbles: true })); }); };
  const click = async (label: string) => { await act(async () => { container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!.click(); }); };
  const menu = () => document.querySelector(".na-model-menu");

  it("shows the worker's reported effort unless a local change is pending, without applying anything on open", async () => {
    const onLaunch = vi.fn();
    const render = (reported?: string, chosen = "", applied = "") => act(async () => {
      root.render(createElement(Composer, {
        session: session({ nativeId: "worker", engine: "claude", model: "cpa/fixture", effort: reported }),
        launch: { model: "", effort: chosen }, appliedEffort: applied, onLaunch,
        features: ["launchOptions"], onSend: async () => ({}), onInterrupt: async () => ({}),
      }));
    });
    const level = () => container.querySelector(".na-effort")?.textContent;
    await render();
    expect(level()).toBeUndefined();
    await render("xhigh");
    expect(level()).toBe("很高");
    await render("xhigh", "high", "high");
    expect(level()).toBe("很高");
    await render("xhigh", "medium", "high");
    expect(level()).toBe("中");
    await click("模型设置");
    expect(onLaunch).not.toHaveBeenCalled();
  });

  it("shows Core's persisted effort on agy sessions and does not fabricate high when effort is unknown", async () => {
    fetchModels.mockResolvedValue({
      models: [
        { id: "gemini-4-neon", label: "Gemini Neon", efforts: ["low", "medium", "high", "xhigh"] },
        { id: "gemini-4-hydrogen", label: "Gemini Hydrogen", efforts: ["low", "medium", "high", "xhigh"] },
      ],
      current: undefined,
      currentEffort: undefined,
    });
    const onLaunch = vi.fn();
    const render = (reported?: string, chosen = "", applied = "") => act(async () => {
      root.render(createElement(Composer, {
        session: session({
          deviceId: "dev-agy-effort",
          nativeId: "agy-1",
          engine: "agy",
          model: "gemini-4-neon",
          effort: reported,
          state: "idle",
          liveIn: "background",
          sendVia: "acp",
          terminal: undefined,
        }),
        launch: { model: "", effort: chosen },
        appliedEffort: applied,
        onLaunch,
        features: ["launchOptions", "models"],
        onSend: async () => ({}),
        onInterrupt: async () => ({}),
      }));
    });
    const level = () => container.querySelector(".na-effort")?.textContent;
    await render();
    await flush();
    expect(level()).toBeUndefined();
    await render("xhigh");
    await flush();
    expect(level()).toBe("很高");
    await render("xhigh", "high", "high");
    expect(level()).toBe("很高");
    await render("xhigh", "medium", "high");
    expect(level()).toBe("中");
  });

  it("shows the model on one button before the photo picker and context ring", async () => {
    await show(session({ model: "claude-opus-5" }));
    const labels = actionLabels();
    expect(labels.filter(label => label === "模型设置")).toHaveLength(1);
    expect(labels.indexOf("模型设置")).toBeLessThan(labels.indexOf("选择图片"));
    expect(labels.indexOf("选择图片")).toBe(labels.indexOf("上下文用量") - 1);
    expect(container.querySelector('button[aria-label="模型设置"] span')?.textContent).toBe("claude-opus-5");
  });

  it("on a phone shows only the model name there, and no model entry under +", async () => {
    layout.compact = true;
    await show(session({ model: "claude-opus-5" }));
    const trigger = container.querySelector('button[aria-label="模型设置"]')!;
    expect(trigger.classList.contains("na-model-chip")).toBe(true);
    await click("添加");
    expect([...container.querySelectorAll(".na-add-menu button")].map((entry) => entry.textContent)).not.toContain("模型");
    await click("模型设置");
    expect(menu()).toBeTruthy();
  });

  it("closes the context details on a press anywhere but the details, the message field included", async () => {
    await show(session());
    await click("上下文用量");
    expect(container.querySelector(".na-context-detail")).toBeTruthy();
    await press(container.querySelector(".na-context-detail")!);
    expect(container.querySelector(".na-context-detail")).toBeTruthy();
    await press(area());
    expect(container.querySelector(".na-context-detail")).toBeNull();
    await click("上下文用量");
    await press(document.body);
    expect(container.querySelector(".na-context-detail")).toBeNull();
  });

  it("closes the + menu on a press in the message field, and its button still toggles it", async () => {
    await show(session());
    await click("添加");
    expect(container.querySelector(".na-add-menu")).toBeTruthy();
    await press(container.querySelector('button[aria-label="添加"]')!);
    await click("添加");
    expect(container.querySelector(".na-add-menu")).toBeNull();
    await click("添加");
    await press(area());
    expect(container.querySelector(".na-add-menu")).toBeNull();
  });

  it("closes the model menu on a press outside it, and swaps it for the context details in one tap", async () => {
    await show(session());
    await click("模型设置");
    expect(menu()).toBeTruthy();
    await press(menu()!);
    expect(menu()).toBeTruthy();
    await press(area());
    expect(menu()).toBeNull();
    await click("模型设置");
    await press(container.querySelector('button[aria-label="上下文用量"]')!);
    await click("上下文用量");
    expect(menu()).toBeNull();
    expect(container.querySelector(".na-context-detail")).toBeTruthy();
  });
});
