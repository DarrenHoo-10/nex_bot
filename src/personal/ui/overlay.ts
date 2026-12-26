import { useEffect, useLayoutEffect, useRef, type MouseEvent } from "react";

/** False once a page or pane around the element is hidden: a card nobody can see must not answer keys. */
export function onScreen(element: Element | null | undefined): boolean {
  if (!element?.isConnected) return false;
  return typeof element.checkVisibility !== "function" || element.checkVisibility();
}

const KEY_LAYER = "dialog, [role=dialog], [role=alertdialog], [role=menu], [role=listbox], [popover]";

export function isExposed(element: Element): boolean {
  if (!onScreen(element) || element.closest("[inert]")) return false;
  const rect = element.getBoundingClientRect();
  // DOM-only tests may have neither layout nor hit testing.
  if (!rect.width && !rect.height) return true;
  const x = rect.left + rect.width / 2, y = rect.top + rect.height / 2;
  if (x < 0 || x >= window.innerWidth || y < 0 || y >= window.innerHeight) return false;
  if (typeof document.elementFromPoint !== "function") return true;
  const hit = document.elementFromPoint(x, y);
  return !!hit && (element.contains(hit) || hit === element.closest(".plan-card"));
}

// Native disabled blurs a focused button in Chrome. Keep the button in
// the focus order and block both keyboard-generated and pointer clicks.
export function approvalButton(blocked: boolean) {
  return blocked ? {
    "aria-disabled": true,
    onClickCapture(event: MouseEvent<HTMLButtonElement>) {
      event.preventDefault();
      event.stopPropagation();
    },
  } : {};
}

// Enter on an untouched dialog is a shortcut. After a control had focus,
// a browser-induced blur must never turn a retry into the default action.
export function useApprovalKeyGuard(enabled = true) {
  const focused = useRef(false);
  useLayoutEffect(() => {
    if (!enabled) return;
    const focus = (event: FocusEvent) => {
      if (event.target !== document.body && event.target !== document.documentElement) focused.current = true;
    };
    const pointer = (event: PointerEvent) => {
      focused.current = event.target instanceof Element && !!event.target.closest("button, input, textarea, [role=button]");
    };
    const tab = (event: KeyboardEvent) => { if (event.key === "Tab") focused.current = false; };
    document.addEventListener("focusin", focus, true);
    document.addEventListener("pointerdown", pointer, true);
    document.addEventListener("keydown", tab, true);
    return () => {
      document.removeEventListener("focusin", focus, true);
      document.removeEventListener("pointerdown", pointer, true);
      document.removeEventListener("keydown", tab, true);
    };
  }, [enabled]);
  return (event: KeyboardEvent) => !(event.key === "Enter" && focused.current
    && (event.target === document.body || event.target === document.documentElement));
}

/** A mounted card can be clipped by its scroll pane, covered, or behind a focused side dialog. */
export function canHandleApprovalKey(element: Element | null, event: KeyboardEvent): boolean {
  if (!element || !isExposed(element)) return false;
  for (const target of [event.target, document.activeElement]) {
    const layer = target instanceof Element ? target.closest(KEY_LAYER) : null;
    if (layer && !layer.contains(element)) return false;
  }
  for (const dialog of document.querySelectorAll("dialog[open]")) {
    if (!dialog.contains(element)) return false;
  }
  // Two panes can both be visible. Never let listener registration order choose an approval.
  if (element.hasAttribute("data-approval-key") && !element.contains(document.activeElement)) {
    for (const other of document.querySelectorAll("[data-approval-key]")) {
      if (other !== element && isExposed(other)) return false;
    }
  }
  return true;
}

/** Esc closes an open menu wherever the focus is; focus-return.ts hands the focus back. */
export function useEscape(open: boolean, close: () => void) {
  const latest = useRef(close);
  latest.current = close;
  useEffect(() => {
    if (!open) return;
    const key = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      latest.current();
    };
    document.addEventListener("keydown", key, true);
    return () => document.removeEventListener("keydown", key, true);
  }, [open]);
}
