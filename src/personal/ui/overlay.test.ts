// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { canHandleApprovalKey } from "./overlay";

let host: HTMLElement, button: HTMLButtonElement;
const enter = () => new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
const originalHitTest = Object.getOwnPropertyDescriptor(document, "elementFromPoint");
function hitTest(value: Document["elementFromPoint"] | undefined) {
  Object.defineProperty(document, "elementFromPoint", { configurable: true, value });
}

beforeEach(() => {
  host = document.createElement("section");
  button = document.createElement("button");
  host.append(button);
  document.body.append(host);
  button.getBoundingClientRect = () => new DOMRect(20, 40, 60, 20);
  hitTest(() => button);
});

afterEach(() => {
  host.remove();
  if (originalHitTest) Object.defineProperty(document, "elementFromPoint", originalHitTest);
  else Reflect.deleteProperty(document, "elementFromPoint");
});

it("accepts a hit on the primary action or its label at the center", () => {
  expect(canHandleApprovalKey(button, enter())).toBe(true);
  const label = document.createElement("kbd");
  button.append(label);
  const hit = vi.fn(() => label);
  hitTest(hit);
  expect(canHandleApprovalKey(button, enter())).toBe(true);
  expect(hit).toHaveBeenCalledWith(50, 50);
  host.className = "plan-card";
  hitTest(() => host);
  expect(canHandleApprovalKey(button, enter())).toBe(true);
});

it("ignores a card scrolled past the viewport even when part of it remains visible", () => {
  button.getBoundingClientRect = () => new DOMRect(20, -15, 60, 20);
  expect(canHandleApprovalKey(button, enter())).toBe(false);
});

it("ignores a covered or clipped action", () => {
  hitTest(() => document.body);
  expect(canHandleApprovalKey(button, enter())).toBe(false);
  hitTest(() => null);
  expect(canHandleApprovalKey(button, enter())).toBe(false);
});

it("rejects hidden and detached actions", () => {
  button.checkVisibility = () => false;
  expect(canHandleApprovalKey(button, enter())).toBe(false);
  button.checkVisibility = () => true;
  button.remove();
  expect(canHandleApprovalKey(button, enter())).toBe(false);
});

it("leaves keys to a focused peek even when it does not cover the action", () => {
  const peek = document.createElement("div");
  peek.setAttribute("role", "dialog");
  peek.tabIndex = -1;
  host.append(peek);
  peek.focus();
  expect(canHandleApprovalKey(button, enter())).toBe(false);
  peek.append(button);
  expect(canHandleApprovalKey(button, enter())).toBe(true);
});

it("checks the original event target even when focus has moved", () => {
  const menu = document.createElement("div");
  menu.setAttribute("role", "menu");
  host.append(menu);
  const event = enter();
  menu.dispatchEvent(event);
  expect(canHandleApprovalKey(button, event)).toBe(false);
});

it("blocks another open native dialog but lets its own dialog handle Escape", () => {
  const dialog = document.createElement("dialog");
  dialog.setAttribute("open", "");
  host.append(dialog);
  const event = new KeyboardEvent("keydown", { key: "Escape" });
  expect(canHandleApprovalKey(button, event)).toBe(false);
  dialog.append(button);
  expect(canHandleApprovalKey(button, event)).toBe(true);
});

it("does not guess between two exposed cards and ignores a covered competitor", () => {
  const other = document.createElement("button");
  host.append(other);
  button.dataset.approvalKey = other.dataset.approvalKey = "";
  other.getBoundingClientRect = () => new DOMRect(120, 40, 60, 20);
  hitTest(x => x > 100 ? other : button);
  expect(canHandleApprovalKey(button, enter())).toBe(false);
  expect(canHandleApprovalKey(other, enter())).toBe(false);
  other.focus();
  expect(canHandleApprovalKey(other, enter())).toBe(true);
  expect(canHandleApprovalKey(button, enter())).toBe(false);
  other.blur();
  hitTest(() => button);
  expect(canHandleApprovalKey(button, enter())).toBe(true);
  expect(canHandleApprovalKey(other, enter())).toBe(false);
});

it("supports DOM environments without elementFromPoint or layout", () => {
  hitTest(undefined);
  Object.defineProperty(button, "checkVisibility", { value: undefined });
  expect(canHandleApprovalKey(button, enter())).toBe(true);
  hitTest(() => null);
  button.getBoundingClientRect = () => new DOMRect();
  expect(canHandleApprovalKey(button, enter())).toBe(true);
});
