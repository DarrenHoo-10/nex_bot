// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { StreamingEdge, streamingTail } from "./StreamingEdge";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("reuses the tail, follows appends and recovers from Markdown replacement and whitespace", () => {
  const bubble = document.createElement("div");
  bubble.innerHTML = "<p>first</p><pre><code>code </code></pre><span><i>overlay</i></span>";
  const mark = bubble.lastElementChild!;
  const code = bubble.querySelector("code")!.firstChild as Text;
  expect(streamingTail(bubble, mark)).toBe(code);
  const walk = vi.spyOn(document, "createTreeWalker");
  code.appendData("more");
  expect(streamingTail(bubble, mark, code)).toBe(code);
  expect(walk).not.toHaveBeenCalled();
  const tail = document.createTextNode("尾部  ");
  mark.before(tail, document.createElement("img"), "  ");
  expect(streamingTail(bubble, mark, code)).toBe(tail);
  tail.replaceWith("replacement");
  const replaced = streamingTail(bubble, mark, tail)!;
  expect(replaced.data).toBe("replacement");
  replaced.data = "  ";
  expect(streamingTail(bubble, mark, replaced)).toBe(code);
  bubble.replaceChildren(mark);
  expect(streamingTail(bubble, mark, code)).toBeUndefined();
});

it("measures the latest glyph once per frame and cancels pending work when hidden", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  let frame!: FrameRequestCallback;
  const request = vi.fn((run: FrameRequestCallback) => { frame = run; return 7; });
  const cancel = vi.fn();
  vi.stubGlobal("requestAnimationFrame", request);
  vi.stubGlobal("cancelAnimationFrame", cancel);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const render = (value: string, active = true) => act(async () => {
    root.render(<div><p>{value}</p><StreamingEdge text={value} active={active}/></div>);
  });
  try {
    await render("a");
    await render("abc  ");
    expect(request).toHaveBeenCalledTimes(1);
    const range = document.createRange();
    const rects = vi.fn(() => [new DOMRect(1, 2, 3, 4)]);
    Object.defineProperty(range, "getClientRects", { value: rects });
    vi.spyOn(document, "createRange").mockReturnValue(range);
    frame(16);
    expect(rects).toHaveBeenCalledTimes(1);
    expect(range.endOffset).toBe(3);
    expect(host.querySelector("[data-on]")).toBeTruthy();
    await render("abcd");
    await render("abcd", false);
    expect(cancel).toHaveBeenCalledWith(7);
    expect(host.querySelector("[data-on]")).toBeNull();
  } finally {
    await act(async () => { root.unmount(); });
    host.remove();
  }
});
