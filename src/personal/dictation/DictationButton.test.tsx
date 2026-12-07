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
const panel = () => form.querySelector<HTMLElement>(".dictation-inline");

function Composer({ initial = "前文后文" }: { initial?: string }) {
  const field = useRef<HTMLTextAreaElement>(null);
  const [draft, setDraft] = useState(initial);
  const [dictating, setDictating] = useState(false);
  return <form onSubmit={event => { event.preventDefault(); if (!dictating) sent(draft); }}>
    <textarea ref={field} value={draft} onChange={event => setDraft(event.currentTarget.value)}/>
    <DictationButton field={field} change={next => { setDraft(next); changed(next); }} error={error} activeChange={setDictating}/>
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

async function pointer(type: string, y: number, x = 100) {
  const target: EventTarget = type === "pointerdown" ? mic : window;
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX: x, clientY: y });
  Object.defineProperties(event, { pointerId: { value: 5 }, isPrimary: { value: true } });
  await act(async () => { target.dispatchEvent(event); });
}

it("morphs the composer inline without a full-screen overlay, hides action buttons during hold, streams preview text, and inserts once at the original caret on hold release", async () => {
  await pointer("pointerdown", 300);
  expect(document.querySelector(".dictation-overlay")).toBeNull();
  expect(form.dataset.dictating).toBe("recording");
  expect(form.dataset.dictationMode).toBe("hold");
  expect(panel()?.dataset.mode).toBe("hold");
  expect(panel()?.querySelector(".dictation-status-text")?.textContent).toBe("聆听中");
  expect(panel()?.querySelector(".dictation-placeholder")?.textContent).toBe("请开始说话…");
  expect(panel()?.querySelector('button[aria-label="填入草稿"]')).toBeNull();
  expect(panel()?.querySelector('button[aria-label="取消听写"]')).toBeNull();
  expect(panel()?.querySelector('button[aria-label="直接发送"]')).toBeNull();

  await act(async () => {
    capture.current!.listening?.();
  });
  expect(panel()?.querySelector(".dictation-wave")?.getAttribute("data-connecting")).toBeNull();

  await act(async () => {
    capture.current!.ready?.();
    capture.current!.preview?.("你好");
    capture.current!.level(0.75);
  });
  expect(panel()?.querySelector(".dictation-status-text")?.textContent).toBe("聆听中");
  expect(panel()?.querySelector(".dictation-live")?.textContent).toBe("你好");
  const bars = panel()!.querySelectorAll<HTMLElement>(".dictation-wave i");
  expect(bars).toHaveLength(24);
  expect(Number.parseInt(bars[23].style.height, 10)).toBeGreaterThan(4);

  await pointer("pointermove", 230);
  expect(form.dataset.dictating).toBe("cancelling");
  expect(panel()?.querySelector(".dictation-status-text")?.textContent).toBe("松开取消");
  expect(form.querySelector(".dictation-drag-pill")?.textContent).toContain("松开取消");

  await pointer("pointermove", 275);
  expect(form.dataset.dictating).toBe("recording");
  expect(panel()?.querySelector(".dictation-status-text")?.textContent).toBe("聆听中");

  nowMs += 400;
  await pointer("pointerup", 275);
  expect(form.dataset.dictating).toBe("finishing");
  expect(panel()?.querySelector(".dictation-shimmer")?.textContent).toContain("正在整理定稿");
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(editor.value).toBe("前文后文");

  await act(async () => { capture.current!.done("你好"); capture.current!.done("你好"); });
  expect(panel()).toBeNull();
  expect(form.dataset.dictating).toBeUndefined();
  expect(editor.value).toBe("前文你好后文");
  expect(changed.mock.calls).toEqual([["前文你好后文"]]);
  expect(sent).not.toHaveBeenCalled();

  await act(async () => { container.querySelector<HTMLButtonElement>('button[type="submit"]')!.click(); });
  expect(sent.mock.calls).toEqual([["前文你好后文"]]);
});

it("promotes a quick tap into hands-free mode and supports direct send or draft insertion", async () => {
  await pointer("pointerdown", 300);
  expect(panel()?.querySelector('button[aria-label="填入草稿"]')).toBeNull();
  nowMs += 80;
  await pointer("pointerup", 300);
  expect(panel()).not.toBeNull();
  expect(form.dataset.dictationMode).toBe("handsfree");
  expect(panel()?.querySelector('button[aria-label="填入草稿"]')).not.toBeNull();
  expect(capture.stop).not.toHaveBeenCalled();

  await act(async () => {
    capture.current!.ready?.();
    capture.current!.preview?.("直接发");
  });
  expect(panel()?.querySelector(".dictation-live")?.textContent).toBe("直接发");

  await act(async () => {
    panel()!.querySelector<HTMLButtonElement>('button[aria-label="直接发送"]')!.click();
  });
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(form.dataset.dictating).toBe("finishing");

  await act(async () => capture.current!.done("直接发"));
  expect(panel()).toBeNull();
  expect(editor.value).toBe("前文直接发后文");
  expect(sent.mock.calls).toEqual([["前文直接发后文"]]);
});

it("supports inserting into draft and cancelling via Escape in hands-free mode", async () => {
  await pointer("pointerdown", 300);
  nowMs += 60;
  await pointer("pointerup", 300);

  await act(async () => {
    panel()!.querySelector<HTMLButtonElement>('button[aria-label="填入草稿"]')!.click();
  });
  await act(async () => capture.current!.done("草稿词"));
  expect(editor.value).toBe("前文草稿词后文");
  expect(sent).not.toHaveBeenCalled();

  await pointer("pointerdown", 300);
  nowMs += 60;
  await pointer("pointerup", 300);
  expect(panel()).not.toBeNull();

  await act(async () => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(panel()).toBeNull();
});

it("replaces the selected words only after release when the final transcript arrives early", async () => {
  editor.setSelectionRange(2, 4);
  await pointer("pointerdown", 300);
  await act(async () => capture.current!.done("新词"));
  expect(editor.value).toBe("前文后文");
  nowMs += 400;
  await pointer("pointerup", 300);
  expect(editor.value).toBe("前文新词");
  expect(sent).not.toHaveBeenCalled();
});

it("preserves edits made while waiting for the transcript", async () => {
  await pointer("pointerdown", 300);
  nowMs += 400;
  await pointer("pointerup", 300);
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(editor, "刚改的草稿");
    editor.dispatchEvent(new Event("input", { bubbles: true }));
    editor.setSelectionRange(3, 3);
  });
  await act(async () => capture.current!.done("语音"));
  expect(editor.value).toBe("刚改的语音草稿");
  expect(sent).not.toHaveBeenCalled();
});

it("discards even a final transcript if the finger is released in the cancel area", async () => {
  await pointer("pointerdown", 300);
  await act(async () => capture.current!.done("这句取消"));
  expect(changed).not.toHaveBeenCalled();
  nowMs += 400;
  await pointer("pointerup", 210);
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(panel()).toBeNull();
  await act(async () => capture.current!.done("迟到的结果"));
  expect(changed).not.toHaveBeenCalled();
  expect(editor.value).toBe("前文后文");
  expect(sent).not.toHaveBeenCalled();
});

it("ignores a released recording's late result after switching conversations", async () => {
  await pointer("pointerdown", 300);
  nowMs += 400;
  await pointer("pointerup", 300);
  const previous = capture.current!;
  await act(async () => root.render(<Composer key="another-chat" initial="另一个草稿"/>));
  await act(async () => previous.done("旧会话"));
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(container.querySelector("textarea")!.value).toBe("另一个草稿");
  expect(changed).not.toHaveBeenCalled();
  expect(sent).not.toHaveBeenCalled();
});

it("promotes a non-cancelling pointercancel to hands-free mode and cancels only when already in the cancel zone", async () => {
  await pointer("pointerdown", 300);
  // WebView pointercancel can arrive with clientY=0; it must not falsely trigger cancel.
  await pointer("pointercancel", 0);
  expect(capture.cancel).not.toHaveBeenCalled();
  expect(form.dataset.dictationMode).toBe("handsfree");
  expect(panel()?.querySelector('button[aria-label="填入草稿"]')).not.toBeNull();

  await act(async () => {
    panel()!.querySelector<HTMLButtonElement>('button[aria-label="取消听写"]')!.click();
  });
  expect(capture.cancel).toHaveBeenCalledOnce();

  await pointer("pointerdown", 300);
  await pointer("pointermove", 220);
  expect(form.dataset.dictating).toBe("cancelling");
  await pointer("pointercancel", 220);
  expect(capture.cancel).toHaveBeenCalledTimes(2);
  expect(panel()).toBeNull();
});

it("keeps the session alive in hands-free mode when window blurs during a microphone permission prompt", async () => {
  capture.awaitingPermission = true;
  await pointer("pointerdown", 300);
  await act(async () => { window.dispatchEvent(new Event("blur")); });
  expect(capture.cancel).not.toHaveBeenCalled();
  expect(panel()).not.toBeNull();
  expect(form.dataset.dictationMode).toBe("handsfree");

  capture.awaitingPermission = false;
  await act(async () => { window.dispatchEvent(new Event("blur")); });
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(panel()).toBeNull();
});

it("shows a subtle slow-connection cue only after waiting on service readiness and clears it on ready", async () => {
  vi.useFakeTimers();
  try {
    await pointer("pointerdown", 300);
    await act(async () => { capture.current!.listening?.(); });
    expect(panel()?.querySelector(".dictation-status-text")?.textContent).toBe("聆听中");

    await act(async () => { vi.advanceTimersByTime(1900); });
    expect(panel()?.querySelector(".dictation-status-text")?.textContent).toBe("聆听中 · 连接较慢");
    expect(panel()?.querySelector(".dictation-placeholder")?.textContent).toBe("请开始说话…");

    await act(async () => { capture.current!.ready?.(); });
    expect(panel()?.querySelector(".dictation-status-text")?.textContent).toBe("聆听中");
  } finally {
    vi.useRealTimers();
  }
});
