// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { ChatFileReader } from "./ChatFileReader";
import { api } from "../api";

vi.mock("../api", () => ({ api: vi.fn() }));

it("annotates a selection across highlighted nodes using the original UTF-16 offsets", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const text = '// 🎉\r\nconst value = "<tag>";';
  const start = text.indexOf("const"), quote = text.indexOf('"');
  vi.mocked(api).mockResolvedValueOnce({
    exists: true, content: text, revision: "version", annotations: [],
    highlights: [{ kind: "keyword", start, end: start + 5 }, { kind: "string", start: quote, end: text.lastIndexOf('"') + 1 }],
  }).mockResolvedValueOnce({ annotations: [] });
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  try {
    await act(async () => root.render(<ChatFileReader botId="bot" path="file.ts" mobile={false} close={() => {}} copy={() => {}} copied={false}/>));
    const pre = container.querySelector("pre")!;
    expect(pre.textContent).toBe(text);
    expect(pre.querySelector("tag")).toBeNull();
    const range = document.createRange();
    range.setStart(pre.querySelector("[data-syntax=keyword]")!.firstChild!, 1);
    range.setEnd(pre.querySelector("[data-syntax=string]")!.firstChild!, 3);
    window.getSelection()!.addRange(range);
    document.dispatchEvent(new Event("selectionchange"));
    await act(async () => container.querySelector<HTMLButtonElement>(".file-reader-notes-head button")!.click());
    expect(container.querySelector("form small")?.textContent).toBe(text.slice(start + 1, quote + 3));
    await act(async () => {
      const input = container.querySelector("textarea")!;
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "这段代码");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
    expect(api).toHaveBeenLastCalledWith("preview/annotations", expect.objectContaining({ revision: "version", start: start + 1, end: quote + 3, body: "这段代码" }));
  } finally {
    window.getSelection()?.removeAllRanges();
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  }
});
