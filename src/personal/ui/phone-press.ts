import { useEffect } from "react";
import { PAGER_EVENT } from "./phone-pager";

const ROW = ".contact-item, .cli-row, .na-tasks-entry, .na-d-fold-toggle, .todo-row, .lib-result, .tb-run-card, .me-menu-row, .preferences-nav > button, .create-hub-member, .tb-dispatch-row, .waiting-tray, .phone-activity, [role^=menuitem]";
const CONTROL = "button, summary, [role=button], a[href]";
/** Long enough to be seen when a tap is over in a blink. */
const SHOWN_MS = 120;
/** Delay before highlighting a scrollable row, so starting a vertical scroll or horizontal swipe never flashes it. */
const ROW_DELAY_MS = 90;
/** Finger travel (px) that turns a press into a scroll or swipe. */
const MOVE_SLOP = 8;

/** Phone: whatever the finger is on says so at once, and keeps saying it long enough to notice.
 * Rows wait a moment first, so starting to scroll does not flash them. CSS reads `data-press`. */
export function usePhonePress(enabled: boolean) {
  useEffect(() => {
    if (!enabled) return;
    let node: Element | null = null, since = 0, wait = 0, pointer = -1, startX = 0, startY = 0;
    const timers = new Map<Element, number>();

    const clearNode = (el: Element) => {
      const pending = timers.get(el);
      if (pending !== undefined) { window.clearTimeout(pending); timers.delete(el); }
      el.removeAttribute("data-press");
    };

    const show = () => {
      window.clearTimeout(wait);
      wait = 0;
      if (!node) return;
      const pending = timers.get(node);
      if (pending !== undefined) { window.clearTimeout(pending); timers.delete(node); }
      node.setAttribute("data-press", "");
      since = performance.now();
    };

    const release = (now = false) => {
      const last = node;
      node = null;
      pointer = -1;
      window.clearTimeout(wait);
      wait = 0;
      if (!last?.hasAttribute("data-press")) return;
      const delay = now ? 0 : Math.max(0, SHOWN_MS - (performance.now() - since));
      if (delay <= 0) { clearNode(last); return; }
      const pending = timers.get(last);
      if (pending !== undefined) window.clearTimeout(pending);
      timers.set(last, window.setTimeout(() => { timers.delete(last); last.removeAttribute("data-press"); }, delay));
    };

    const down = (event: PointerEvent) => {
      if (event.pointerType === "mouse" && event.button !== 0) return;
      const target = event.target instanceof Element ? event.target : null, control = target?.closest(CONTROL), row = target?.closest(ROW);
      release(true);
      if (!control || control.matches(":disabled, [aria-disabled=true]")) return;
      // A button inside a row answers for itself; the row's main button answers as the whole row.
      const own = row && (row === control || control.matches(".cli-row-main, .todo-row-content, .lib-result-open, .tb-row-main"));
      node = own ? row : control;
      pointer = event.pointerId;
      startX = event.clientX;
      startY = event.clientY;
      if (own) wait = window.setTimeout(show, ROW_DELAY_MS); else show();
    };

    const move = (event: PointerEvent) => {
      if (event.pointerId !== pointer) return;
      if (Math.hypot(event.clientX - startX, event.clientY - startY) > MOVE_SLOP) release(true);
    };
    const up = (event: PointerEvent) => { if (event.pointerId !== pointer) return; if (wait) show(); release(); };
    const cancel = (event: PointerEvent) => { if (event.pointerId === pointer) release(true); };
    const scroll = () => release(true);
    const pager = (event: Event) => { if ((event as CustomEvent<number | null>).detail !== null) release(true); };

    document.addEventListener("pointerdown", down, true);
    document.addEventListener("pointermove", move, { capture: true, passive: true });
    document.addEventListener("pointerup", up, true);
    document.addEventListener("pointercancel", cancel, true);
    document.addEventListener("scroll", scroll, { capture: true, passive: true });
    window.addEventListener(PAGER_EVENT, pager);

    return () => {
      release(true);
      for (const [el, timer] of timers) { window.clearTimeout(timer); el.removeAttribute("data-press"); }
      timers.clear();
      document.removeEventListener("scroll", scroll, { capture: true });
      document.removeEventListener("pointerdown", down, true);
      document.removeEventListener("pointermove", move, { capture: true });
      document.removeEventListener("pointerup", up, true);
      document.removeEventListener("pointercancel", cancel, true);
      window.removeEventListener(PAGER_EVENT, pager);
    };
  }, [enabled]);
}
