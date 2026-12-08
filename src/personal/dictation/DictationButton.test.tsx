// @vitest-environment happy-dom
import { act, useRef, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DictationButton } from "./DictationButton";

type Callbacks = {
  level(value: number): void;
  listening?(): void;
  ready?(): void;
  preview?(text: string): void;
  done(text: string, error?: string): void;
};
const capture = vi.hoisted(() => ({ current: null as Callbacks | null, awaitingPermission: false, stop: vi.fn(), cancel: vi.fn() }));
vi.mock("./recording", () => ({
  DictationRecording: class {
    constructor(events: Callbacks) { capture.current = events; }
    get awaitingPermission() { return capture.awaitingPermission; }
    start() {}
    stop = capture.stop;
    cancel = capture.cancel;
  },
}));

let container: HTMLDivElement, root: Root, form: HTMLFormElement, mic: HTMLButtonElement, editor: HTMLTextAreaElement;
let nowMs = 1000;
const changed = vi.fn(), sent = vi.fn(), error = vi.fn();
const backdrop = () => document.body.querySelector<HTMLElement>(".dictation-backdrop");

function Composer({ initial = "前文后文", canSend = true }: { initial?: string; canSend?: boolean }) {
  const field = useRef<HTMLTextAreaElement>(null);
  const [draft, setDraft] = useState(initial);
  const [dictating, setDictating] = useState(false);
  return <form onSubmit={event => { event.preventDefault(); if (!dictating) sent(draft); }}>
    <textarea ref={field} value={draft} onChange={event => setDraft(event.currentTarget.value)}/>
    <DictationButton field={field} change={next => { setDraft(next); changed(next); }} error={error} activeChange={setDictating} canSend={canSend}/>
    <button type="submit">发送</button>
  </form>;
}

beforeEach(async () => {
  vi.clearAllMocks();
  capture.current = null;
  capture.awaitingPermission = false;
  nowMs = 1000;
  vi.spyOn(performance, "now").mockImplementation(() => nowMs);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  await act(async () => root.render(<Composer/>));
  form = container.querySelector("form")!;
  mic = container.querySelector<HTMLButtonElement>(".dictation-key")!;
  editor = container.querySelector("textarea")!;
  editor.setSelectionRange(2, 2);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function pointer(type: string, y: number, x = 100, targetOverride?: EventTarget) {
  const target: EventTarget = targetOverride ?? (type === "pointerdown" ? mic : window);
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX: x, clientY: y });
  Object.defineProperties(event, { pointerId: { value: 5 }, isPrimary: { value: true } });
  await act(async () => { target.dispatchEvent(event); });
}

it("renders the full-screen dark backdrop with orb-to-bubble transition, two side zones, and sends directly on release", async () => {
  await pointer("pointerdown", 300, 100);
  expect(backdrop()).not.toBeNull();
  expect(backdrop()?.dataset.zone).toBe("send");
  expect(backdrop()?.querySelector(".dictation-orb")).not.toBeNull();
  expect(backdrop()?.querySelector(".dictation-bubble")).toBeNull();
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 发送");
  const pills = Array.from(backdrop()!.querySelectorAll(".dictation-zone-pill")).map(el => el.textContent);
  expect(pills).toEqual(["取消", "编辑"]);

  await act(async () => {
    capture.current!.listening?.();
    capture.current!.level(0.75);
  });
  expect(backdrop()?.querySelector(".dictation-orb")?.getAttribute("data-connecting")).toBeNull();

  await act(async () => {
    capture.current!.ready?.();
    capture.current!.preview?.("你好");
  });
  expect(backdrop()?.querySelector(".dictation-orb")).toBeNull();
  expect(backdrop()?.querySelector(".dictation-bubble")?.textContent).toBe("你好");

  nowMs += 400;
  await pointer("pointerup", 300, 100);
  expect(backdrop()?.dataset.phase).toBe("finishing");
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("整理中…");
  expect(capture.stop).toHaveBeenCalledOnce();

  await act(async () => { capture.current!.done("你好"); capture.current!.done("你好"); });
  expect(backdrop()).toBeNull();
  expect(editor.value).toBe("前文你好后文");
  expect(changed.mock.calls).toEqual([["前文你好后文"]]);
  expect(sent.mock.calls).toEqual([["前文你好后文"]]);
});

it("slides right into Edit zone to insert into the draft without sending", async () => {
  await pointer("pointerdown", 300, 100);
  await act(async () => { capture.current!.ready?.(); capture.current!.preview?.("编辑草稿"); });

  await pointer("pointermove", 230, 160);
  expect(backdrop()?.dataset.zone).toBe("edit");
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 编辑");
  expect(backdrop()?.querySelector(".dictation-zone-pill.is-edit")?.getAttribute("data-active")).toBe("true");

  nowMs += 400;
  await pointer("pointerup", 230, 160);
  expect(capture.stop).toHaveBeenCalledOnce();
  await act(async () => { capture.current!.done("编辑草稿"); });
  expect(backdrop()).toBeNull();
  expect(editor.value).toBe("前文编辑草稿后文");
  expect(sent).not.toHaveBeenCalled();
});

it("slides left into Cancel zone and discards even an early final transcript", async () => {
  await pointer("pointerdown", 300, 100);
  await act(async () => { capture.current!.done("这句取消"); });
  expect(changed).not.toHaveBeenCalled();

  await pointer("pointermove", 230, 40);
  expect(backdrop()?.dataset.zone).toBe("cancel");
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 取消");
  expect(backdrop()?.querySelector(".dictation-zone-pill.is-cancel")?.getAttribute("data-active")).toBe("true");

  nowMs += 400;
  await pointer("pointerup", 230, 40);
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(backdrop()).toBeNull();
  expect(editor.value).toBe("前文后文");
  expect(sent).not.toHaveBeenCalled();
});

it("cancels an accidental short tap instead of entering hands-free mode", async () => {
  await pointer("pointerdown", 300, 100);
  nowMs += 80;
  await pointer("pointerup", 300, 100);
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(capture.stop).not.toHaveBeenCalled();
  expect(backdrop()).toBeNull();
});

it("falls back to inserting into the draft when direct send is unavailable", async () => {
  await act(async () => root.render(<Composer canSend={false}/>));
  mic = container.querySelector<HTMLButtonElement>(".dictation-key")!;
  editor = container.querySelector("textarea")!;
  editor.setSelectionRange(2, 2);

  await pointer("pointerdown", 300, 100);
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 填入");
  nowMs += 400;
  await pointer("pointerup", 300, 100);
  await act(async () => { capture.current!.done("草稿词"); });
  expect(editor.value).toBe("前文草稿词后文");
  expect(sent).not.toHaveBeenCalled();
});

it("preserves draft edits made while finishing and ignores late results after switching conversations", async () => {
  await pointer("pointerdown", 300, 100);
  await pointer("pointermove", 230, 160);
  nowMs += 400;
  await pointer("pointerup", 230, 160);
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(editor, "刚改的草稿");
    editor.dispatchEvent(new Event("input", { bubbles: true }));
    editor.setSelectionRange(3, 3);
  });
  await act(async () => capture.current!.done("语音"));
  expect(editor.value).toBe("刚改的语音草稿");
  expect(sent).not.toHaveBeenCalled();

  await pointer("pointerdown", 300, 100);
  nowMs += 400;
  await pointer("pointerup", 300, 100);
  const previous = capture.current!;
  await act(async () => root.render(<Composer key="another-chat" initial="另一个草稿"/>));
  await act(async () => previous.done("旧会话"));
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(container.querySelector("textarea")!.value).toBe("另一个草稿");
});

it("saves spoken text to draft on unexpected pointercancel and cancels on Escape or page hide", async () => {
  await pointer("pointerdown", 300, 100);
  await pointer("pointercancel", 0, 100);
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(capture.cancel).not.toHaveBeenCalled();
  await act(async () => { capture.current!.done("保底文字"); });
  expect(editor.value).toBe("前文保底文字后文");
  expect(sent).not.toHaveBeenCalled();

  await pointer("pointerdown", 300, 100);
  await act(async () => { window.dispatchEvent(new Event("blur")); });
  expect(backdrop()).not.toBeNull();
  expect(capture.cancel).not.toHaveBeenCalled();

  Object.defineProperty(document, "hidden", { configurable: true, value: true });
  try {
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    expect(capture.cancel).toHaveBeenCalledOnce();
    expect(backdrop()).toBeNull();
  } finally {
    Object.defineProperty(document, "hidden", { configurable: true, value: false });
  }

  await pointer("pointerdown", 300, 100);
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });
  expect(capture.cancel).toHaveBeenCalledTimes(2);
  expect(backdrop()).toBeNull();
});

it("shows the idle press-to-talk bar on touch devices where tap focuses typing and hold starts dictation", async () => {
  vi.useFakeTimers();
  try {
    (window as unknown as { nex?: { platform: string } }).nex = { platform: "android" };
    await act(async () => root.render(<Composer key="touch-composer" initial=""/>));
    form = container.querySelector("form")!;
    editor = container.querySelector("textarea")!;
    vi.spyOn(editor, "getBoundingClientRect").mockReturnValue({ top: 10, left: 10, width: 240, height: 44, bottom: 54, right: 250, x: 10, y: 10, toJSON: () => ({}) });
    vi.spyOn(form, "getBoundingClientRect").mockReturnValue({ top: 0, left: 0, width: 320, height: 96, bottom: 96, right: 320, x: 0, y: 0, toJSON: () => ({}) });
    await act(async () => { window.dispatchEvent(new Event("resize")); });

    const fieldBar = form.querySelector<HTMLButtonElement>(".dictation-field-bar");
    expect(fieldBar).not.toBeNull();
    expect(fieldBar?.textContent).toContain("可按住 转文字");

    // Hold for >= 180ms starts full-screen dictation without focusing the textarea.
    await pointer("pointerdown", 30, 120, fieldBar!);
    await act(async () => { vi.advanceTimersByTime(200); });
    expect(backdrop()).not.toBeNull();
    nowMs += 400;
    await pointer("pointerup", 30, 120);
    await act(async () => { capture.current!.done("按住说"); });
    expect(sent.mock.calls).toEqual([["按住说"]]);
  } finally {
    delete (window as unknown as { nex?: unknown }).nex;
    vi.useRealTimers();
  }
});
