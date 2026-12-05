// @vitest-environment happy-dom
import { act, useRef, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DictationButton } from "./DictationButton";

type Callbacks = { level(value: number): void; done(text: string, error?: string): void };
const capture = vi.hoisted(() => ({ current: null as Callbacks | null, stop: vi.fn(), cancel: vi.fn() }));
vi.mock("./recording", () => ({
  DictationRecording: class {
    constructor(events: Callbacks) { capture.current = events; }
    start() {}
    stop = capture.stop;
    cancel = capture.cancel;
  },
}));

let container: HTMLDivElement, root: Root, mic: HTMLButtonElement, editor: HTMLTextAreaElement;
const changed = vi.fn(), sent = vi.fn(), error = vi.fn();
const overlay = () => document.querySelector<HTMLElement>(".dictation-overlay");

function Composer({ initial = "前文后文" }: { initial?: string }) {
  const field = useRef<HTMLTextAreaElement>(null);
  const [draft, setDraft] = useState(initial);
  return <form onSubmit={event => { event.preventDefault(); sent(draft); }}>
    <textarea ref={field} value={draft} onChange={event => setDraft(event.currentTarget.value)}/>
    <DictationButton field={field} change={next => { setDraft(next); changed(next); }} error={error}/>
    <button type="submit">发送</button>
  </form>;
}

beforeEach(async () => {
  vi.clearAllMocks();
  capture.current = null;
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  await act(async () => root.render(<Composer/>));
  mic = container.querySelector<HTMLButtonElement>(".dictation-key")!;
  mic.setPointerCapture = vi.fn();
  editor = container.querySelector("textarea")!;
  editor.setSelectionRange(2, 2);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function pointer(type: string, y: number) {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientY: y });
  Object.defineProperties(event, { pointerId: { value: 5 }, isPrimary: { value: true } });
  await act(async () => { mic.dispatchEvent(event); });
}

it("inserts once at the original caret after sliding back and leaves sending to the form", async () => {
  await pointer("pointerdown", 300);
  expect(overlay()?.textContent).toBe("松开输入，上滑取消");
  await act(async () => capture.current!.level(0.75));
  const bars = overlay()!.querySelectorAll("i");
  expect(bars).toHaveLength(7);
  expect(bars[6].style.height).toBe("42px");
  await pointer("pointermove", 230);
  expect(overlay()?.textContent).toBe("松开取消");
  await pointer("pointermove", 275);
  expect(overlay()?.textContent).toBe("松开输入，上滑取消");
  await pointer("pointerup", 275);
  expect(overlay()).toBeNull();
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(editor.value).toBe("前文后文");
  await act(async () => { capture.current!.done("你好"); capture.current!.done("你好"); });
  expect(editor.value).toBe("前文你好后文");
  expect(changed.mock.calls).toEqual([["前文你好后文"]]);
  expect(sent).not.toHaveBeenCalled();
  await act(async () => { container.querySelector<HTMLButtonElement>('button[type="submit"]')!.click(); });
  expect(sent.mock.calls).toEqual([["前文你好后文"]]);
});

it("replaces the selected words only after release when the final transcript arrives early", async () => {
  editor.setSelectionRange(2, 4);
  await pointer("pointerdown", 300);
  await act(async () => capture.current!.done("新词"));
  expect(editor.value).toBe("前文后文");
  await pointer("pointerup", 300);
  expect(editor.value).toBe("前文新词");
  expect(sent).not.toHaveBeenCalled();
});

it("preserves edits made while waiting for the transcript", async () => {
  await pointer("pointerdown", 300);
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
  await pointer("pointerup", 210);
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(overlay()).toBeNull();
  await act(async () => capture.current!.done("迟到的结果"));
  expect(changed).not.toHaveBeenCalled();
  expect(editor.value).toBe("前文后文");
  expect(sent).not.toHaveBeenCalled();
});

it("ignores a released recording's late result after switching conversations", async () => {
  await pointer("pointerdown", 300);
  await pointer("pointerup", 300);
  const previous = capture.current!;
  await act(async () => root.render(<Composer key="another-chat" initial="另一个草稿"/>));
  await act(async () => previous.done("旧会话"));
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(container.querySelector("textarea")!.value).toBe("另一个草稿");
  expect(changed).not.toHaveBeenCalled();
  expect(sent).not.toHaveBeenCalled();
});
