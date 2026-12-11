// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { HarnessMark } from "./HarnessMark";
import { resolveHarnessBrand } from "./harnessBrand";

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("HarnessMark", () => {
  it("resolves Antigravity aliases to the agy harness brand", () => {
    for (const key of ["agy", "antigravity", "Antigravity CLI", "google-antigravity"]) {
      const brand = resolveHarnessBrand(key);
      expect(brand.id).toBe("agy");
      expect(brand.known).toBe(true);
    }
  });

  it("renders the Antigravity SVG mark instead of the fallback letter A", () => {
    act(() => {
      root.render(
        createElement(
          "div",
          null,
          createElement(HarnessMark, { agentId: "agy", size: "sm" }),
          createElement(HarnessMark, { agentId: "antigravity", size: "md" }),
        ),
      );
    });

    const marks = Array.from(container.querySelectorAll(".harness-mark"));
    expect(marks).toHaveLength(2);
    for (const mark of marks) {
      expect(mark.getAttribute("data-harness")).toBe("agy");
      expect(mark.querySelector("svg")).not.toBeNull();
      expect(mark.querySelector("b")).toBeNull();
    }

    const clipIds = marks.map((mark) => mark.querySelector("clipPath")?.getAttribute("id"));
    expect(clipIds[0]).toBeTruthy();
    expect(clipIds[1]).toBeTruthy();
    expect(clipIds[0]).not.toBe(clipIds[1]);
  });

  it("renders Codex with the classic ChatGPT blossom mark on a clean white tile", () => {
    const brand = resolveHarnessBrand("codex");
    expect(brand.id).toBe("codex");
    expect(brand.markBg).toBe("#FFFFFF");
    expect(brand.markFg).toBe("#111111");

    act(() => {
      root.render(createElement(HarnessMark, { agentId: "codex", size: "sm" }));
    });

    const mark = container.querySelector(".harness-mark");
    expect(mark?.getAttribute("data-harness")).toBe("codex");
    const path = mark?.querySelector("svg path")?.getAttribute("d") ?? "";
    expect(path.startsWith("M22.2819 9.8211")).toBe(true);
  });

  it("supports animated bare glyphs for known harnesses without emitting text", () => {
    act(() => {
      root.render(
        createElement(
          "div",
          null,
          createElement(HarnessMark, { agentId: "claude", size: "sm", bare: true, animated: true }),
          createElement(HarnessMark, { agentId: "codex", size: "sm", bare: true, animated: true }),
          createElement(HarnessMark, { agentId: "agy", size: "sm", bare: true, animated: true }),
          createElement(HarnessMark, { agentId: "zcode", size: "sm", bare: true, animated: true }),
          createElement(HarnessMark, { agentId: "unknown-tool", size: "sm", bare: true, animated: true }),
        ),
      );
    });

    const marks = Array.from(container.querySelectorAll(".harness-mark"));
    expect(marks).toHaveLength(4);
    expect(container.textContent).toBe("");
    for (const mark of marks) {
      expect(mark.getAttribute("data-bare")).toBe("1");
      expect(mark.getAttribute("data-animated")).toBe("1");
      expect(mark.querySelector("svg")).not.toBeNull();
    }
  });
});
