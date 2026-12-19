// @vitest-environment happy-dom
import { act, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { quotePrefix, SelectableMessage } from "./MessageSelection";
import { SelectionBar } from "./SelectionBar";

const quote = vi.fn(), toggle = vi.fn();
let root: Root, host: HTMLDivElement, bubble: Element, doc: Element;
const menu = () => host.querySelector<HTMLElement>(".selection-bar");

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  host = document.body.appendChild(document.createElement("div"));
  host.className = "workspace-stage";
  root = createRoot(host);
  const transcript = createRef<HTMLDivElement>();
  await act(async () => root.render(<>
    <SelectionBar root={transcript} onQuote={quote}/>
    <div ref={transcript}>
      <SelectableMessage id="user" toggle={toggle} selection={null}>
        <article className="message" data-message-id="user">
          <div className="bubble"><div className="markdown">用户提问</div></div>
        </article>
      </SelectableMessage>
      <article className="message" data-message-id="reply">
        <div className="doc-body"><div className="markdown">开头<strong>重点</strong>结尾</div></div>
      </article>
    </div>
  </>));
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

it("quotes just the selected document text when a drag ends outside the transcript", () => {
  act(() => {
    doc.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "mouse", button: 0 }));
    select(doc.firstChild!, 1, doc.lastChild!, 1);
  });
  expect(menu()).toBeNull();
  act(() => {
    window.dispatchEvent(new PointerEvent("pointerup"));
    vi.advanceTimersByTime(20);
  });
  act(() => menu()!.querySelectorAll("button")[1]!.click());
  expect(quote).toHaveBeenCalledWith("头重点结", "reply");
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
