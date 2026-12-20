// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipLayer } from "./TooltipLayer";

let root: Root, host: HTMLDivElement, icon: HTMLButtonElement, text: HTMLButtonElement;
beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  await act(async () => root.render(<>
    <TooltipLayer/>
    <button title="添加"><span/><span/></button>
    <button title="保存更改">保存</button>
    <button title=""/>
  </>));
  [icon, text] = host.querySelectorAll("button");
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const tip = () => document.querySelector('[role="tooltip"]');
const pointer = (target: Element, type: string, pointerType = "mouse", relatedTarget: Element | null = null) => {
  target.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerType, relatedTarget }));
};

it("temporarily moves the nearest title and supplies a name only to an unlabelled icon", () => {
  pointer(icon.children[0], "pointerover");
  expect(icon.hasAttribute("title")).toBe(false);
  expect(icon.dataset.nbTitle).toBe("添加");
  expect(icon.getAttribute("aria-label")).toBe("添加");
  vi.advanceTimersByTime(449);
  expect(tip()).toBeNull();
  pointer(icon.children[0], "pointerout", "mouse", icon.children[1]);
  pointer(icon.children[1], "pointerover");
  vi.advanceTimersByTime(1);
  expect(tip()?.textContent).toBe("添加");
  pointer(icon, "pointerout");
  expect(icon.title).toBe("添加");
  expect(icon.hasAttribute("data-nb-title")).toBe(false);
  expect(icon.hasAttribute("aria-label")).toBe(false);
  expect(tip()).toBeNull();

  vi.advanceTimersByTime(250);
  pointer(text, "pointerover");
  expect(tip()?.textContent).toBe("保存更改");
  expect(text.hasAttribute("aria-label")).toBe(false);
  pointer(text, "pointerdown");
  expect(tip()).toBeNull();
  expect(text.title).toBe("保存更改");
});

it("restores on blur, scroll, click and Escape without removing an existing accessible name", () => {
  icon.setAttribute("aria-label", "新建");
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
  icon.focus();
  expect(tip()?.textContent).toBe("添加");
  icon.blur();
  expect(tip()).toBeNull();
  expect(icon.title).toBe("添加");
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
  icon.focus();
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  expect(tip()).toBeNull();
  expect(icon.title).toBe("添加");
  expect(icon.getAttribute("aria-label")).toBe("新建");
  pointer(text, "pointerover");
  host.dispatchEvent(new Event("scroll"));
  expect(tip()).toBeNull();
  expect(text.title).toBe("保存更改");
  pointer(text, "pointerover");
  text.click();
  expect(tip()).toBeNull();
});

it("ignores touch, emulated mouse events, non-keyboard focus, and touch-only devices", () => {
  pointer(icon, "pointerover", "touch");
  pointer(icon, "pointerdown", "touch");
  icon.focus();
  vi.advanceTimersByTime(500);
  expect(icon.title).toBe("添加");
  expect(icon.hasAttribute("data-nb-title")).toBe(false);
  expect(tip()).toBeNull();

  // Emulated mouse pointerover shortly after touch is blocked.
  pointer(text, "pointerover", "mouse");
  vi.advanceTimersByTime(450);
  expect(tip()).toBeNull();

  // Programmatic focus or typing does not open tooltips.
  vi.advanceTimersByTime(1000);
  text.focus();
  expect(tip()).toBeNull();
  text.blur();
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }));
  text.focus();
  expect(tip()).toBeNull();
  text.blur();

  // Touch-only devices never show tooltips even for mouse events or Tab focus.
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(any-hover: none)" }));
  pointer(text, "pointerover", "mouse");
  vi.advanceTimersByTime(500);
  expect(tip()).toBeNull();
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
  icon.focus();
  expect(tip()).toBeNull();
  vi.unstubAllGlobals();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

  pointer(text, "pointerover");
  pointer(text, "pointerout");
  pointer(host.querySelector('[title=""]')!, "pointerover");
  vi.advanceTimersByTime(500);
  expect(text.title).toBe("保存更改");
  expect(tip()).toBeNull();
});
