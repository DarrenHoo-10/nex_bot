// @vitest-environment happy-dom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AnnotatedMessage } from "../cli-agents/AnnotatedMessage";
import type { Note } from "../cli-agents/WorkbenchReview";
import { quotePrefix, SelectableMessage } from "./MessageSelection";

const onNotesChange = vi.fn(), toggle = vi.fn();
let root: Root, host: HTMLDivElement, bubble: Element, doc: Element;
const menu = () => host.querySelector<HTMLElement>(".na-note-editor");

function Harness() {
  const [notes, setNotes] = useState<Note[]>([]);
  const update = (next: Note[]) => {
    setNotes(next);
    onNotesChange(next);
  };
  return (
    <div>
      <SelectableMessage id="user" toggle={toggle} selection={null}>
        <article className="message" data-message-id="user">
          <div className="bubble">
            <AnnotatedMessage id="user" notes={notes} onNotes={update}>
              <div className="markdown">用户提问</div>
            </AnnotatedMessage>
          </div>
        </article>
      </SelectableMessage>
      <article className="message" data-message-id="reply">
        <div className="doc-body">
          <AnnotatedMessage id="reply" notes={notes} onNotes={update}>
            <div className="markdown">开头<strong>重点</strong>结尾</div>
          </AnnotatedMessage>
        </div>
      </article>
    </div>
  );
}

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  host = document.body.appendChild(document.createElement("div"));
  host.className = "workspace-stage";
  root = createRoot(host);
  await act(async () => root.render(<Harness/>));
  bubble = host.querySelector(".bubble .markdown")!;
  doc = host.querySelector(".doc-body .markdown")!;
});

afterEach(async () => {
  await act(async () => root.unmount());
  window.getSelection()?.removeAllRanges();
  host.remove();
  vi.restoreAllMocks();
  vi.clearAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function select(start: Node, from: number, end: Node, to: number) {
  const range = document.createRange();
  range.setStart(start, from);
  range.setEnd(end, to);
  window.getSelection()!.removeAllRanges();
  window.getSelection()!.addRange(range);
  document.dispatchEvent(new Event("selectionchange"));
  vi.advanceTimersByTime(20);
}

it("keeps every selected line but still shortens whole-message quotes", () => {
  const long = "文".repeat(150);
  const message = { author: "我", text: `第一行\r\n\r\n${long}` };
  expect(quotePrefix({ ...message, isSelection: true })).toBe(`> 我：第一行\n> \n> ${long}\n\n`);
  expect(quotePrefix({ ...message, isSelection: false })).toBe(`> 我：第一行 ${long.slice(0, 136)}\n\n`);
});

it("annotates selected document text when a drag ends outside the transcript", () => {
  act(() => {
    doc.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "mouse", button: 0 }));
    select(doc.firstChild!, 1, doc.lastChild!, 1);
  });
  expect(menu()).toBeNull();
  act(() => {
    window.dispatchEvent(new PointerEvent("pointerup"));
    vi.advanceTimersByTime(20);
  });
  const buttons = menu()!.querySelectorAll("button");
  expect(buttons[1]?.textContent).toBe("添加注释");
  act(() => buttons[1]!.click());
  const input = menu()!.querySelector<HTMLInputElement>(".na-note-input")!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "需要补充说明");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  act(() => menu()!.querySelector<HTMLButtonElement>(".na-save-note")!.click());
  expect(onNotesChange).toHaveBeenCalledWith([
    expect.objectContaining({ message: "reply", quote: "头重点结", body: "需要补充说明" }),
  ]);
  expect(menu()).toBeNull();
});

it("keeps touch long-press and handle adjustments out of whole-message selection", async () => {
  const copy = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
  act(() => {
    bubble.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, isPrimary: true, pointerType: "touch", button: 0 }));
    vi.advanceTimersByTime(600);
    bubble.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    select(bubble.firstChild!, 0, bubble.firstChild!, 2);
  });
  expect(toggle).not.toHaveBeenCalled();
  expect(menu()).not.toBeNull();
  act(() => select(bubble.firstChild!, 2, bubble.firstChild!, 4));
  await act(async () => menu()!.querySelector("button")!.click());
  expect(copy).toHaveBeenCalledWith("提问");
  act(() => select(bubble.firstChild!, 0, doc.lastChild!, 1));
  expect(menu()).toBeNull();
});

it("hands the Android toolbar back to the annotation editor and to cross-message selections", () => {
  const platform = document.documentElement.dataset.platform;
  const visibility: boolean[] = [];
  const changed = (event: Event) => { visibility.push((event as CustomEvent<boolean>).detail); };
  document.documentElement.dataset.platform = "android";
  window.addEventListener("nex-android-message-menu", changed);
  try {
    act(() => select(bubble.firstChild!, 0, bubble.firstChild!, 2));
    act(() => select(bubble.firstChild!, 0, bubble.firstChild!, 4));
    expect(visibility).toEqual([true]);
    expect(menu()?.querySelector("button")?.textContent).toBe("复制");
    act(() => menu()!.querySelectorAll("button")[1]!.click());
    expect(menu()?.querySelector(".na-note-input")).not.toBeNull();
    expect(visibility).toEqual([true, false]);
    act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    act(() => select(bubble.firstChild!, 1, bubble.firstChild!, 3));
    act(() => select(bubble.firstChild!, 0, doc.lastChild!, 1));
    expect(visibility).toEqual([true, false, true, false]);
  } finally {
    window.removeEventListener("nex-android-message-menu", changed);
    if (platform === undefined) delete document.documentElement.dataset.platform;
    else document.documentElement.dataset.platform = platform;
  }
});

it("does not trigger message selection on long-press outside markdown text", () => {
  const article = host.querySelector<HTMLElement>('[data-message-id="user"]')!;
  act(() => {
    article.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, isPrimary: true, pointerType: "touch", button: 0 }));
    vi.advanceTimersByTime(600);
    article.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    article.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, isPrimary: true, pointerType: "mouse", button: 0 }));
    vi.advanceTimersByTime(600);
  });
  expect(toggle).not.toHaveBeenCalled();
});
