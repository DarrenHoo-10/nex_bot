// The phone's "等你处理" sheet opens out of the bar it came from and folds back into it.
// Consecutive items keep the sheet in place: its height settles to the next one while the text changes.
import { useLayoutEffect, useRef } from "react";
import { prefersReducedMotion } from "../ui/motion";

const SHEET = ".is-mobile-sheet";
const SETTLE = "cubic-bezier(.32, .72, 0, 1)";
const RADIUS = 34;
let origin: DOMRect | undefined;
let leaving: { ghost: HTMLElement; height: number } | undefined;

/** Called with the bar that was tapped, just before the sheet opens. */
export function rememberSheetOrigin(opener: HTMLElement) { origin = opener.closest(".phone-accessory")?.getBoundingClientRect() ?? opener.getBoundingClientRect(); }

/** The sheet's outline at `origin`, as a clip of the sheet itself. */
function folded(sheet: DOMRect) {
  const from = origin;
  if (!from?.width) return `inset(100% 0 0 0 round ${RADIUS}px)`;
  const edge = (value: number) => `${Math.max(0, value)}px`;
  return `inset(${edge(from.top - sheet.top)} ${edge(sheet.right - from.right)} ${edge(sheet.bottom - from.bottom)} ${edge(from.left - sheet.left)} round ${from.height / 2}px)`;
}
const open = `inset(0 0 0 0 round ${RADIUS}px)`;

function enter(sheet: HTMLElement, previous: typeof leaving) {
  const content = [...sheet.children] as HTMLElement[];
  if (previous) {
    previous.ghost.remove();
    const height = sheet.getBoundingClientRect().height;
    sheet.animate([{ height: `${previous.height}px` }, { height: `${height}px` }], { duration: 380, easing: SETTLE });
    for (const node of content) node.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 260, easing: "ease-out" });
    return;
  }
  const box = sheet.getBoundingClientRect();
  sheet.parentElement!.animate([{ backgroundColor: "transparent" }, {}], { duration: 320, easing: "ease-out" });
  sheet.animate([{ clipPath: folded(box) }, { clipPath: open }], { duration: 460, easing: SETTLE });
  for (const node of content) node.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 220, delay: 50, easing: "ease-out", fill: "backwards" });
}

function leave(ghost: HTMLElement) {
  const copy = ghost.querySelector<HTMLElement>(SHEET), overlay = copy?.parentElement;
  if (!copy || !overlay) { ghost.remove(); return; }
  // A sheet thrown away by hand leaves from where the finger let go.
  const options = { duration: 360, easing: SETTLE, fill: "forwards" as const }, from = copy.style.transform || "none";
  copy.style.transform = "none";
  const target = folded(copy.getBoundingClientRect());
  const anim = copy.animate([{ clipPath: open, transform: from }, { clipPath: target, transform: "none" }], options);
  copy.animate([{ opacity: 1 }, { opacity: 1, offset: 0.55 }, { opacity: 0 }], { ...options, easing: "linear" });
  for (const node of copy.children) node.animate([{ opacity: 1 }, { opacity: 0 }], { ...options, duration: 140, easing: "linear" });
  overlay.animate([{}, { backgroundColor: "transparent" }], options);
  const done = () => { window.clearTimeout(timer); ghost.remove(); };
  const timer = window.setTimeout(done, 400);
  anim.finished.then(done, done);
}

/** Render inside the stage, before the sheet, and key it by item: on unmount the old sheet is still in the page. */
export function SheetMotion() {
  const anchor = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const root = anchor.current?.closest<HTMLElement>(".waiting-sheet-stage");
    const previous = leaving;
    leaving = undefined;
    if (!root || prefersReducedMotion() || typeof root.animate !== "function") { previous?.ghost.remove(); return; }
    let observer: MutationObserver | undefined;
    const sheet = root.querySelector<HTMLElement>(SHEET);
    if (sheet) enter(sheet, previous);
    else {
      // The request's content may still be on its way.
      observer = new MutationObserver(() => {
        const late = root.querySelector<HTMLElement>(SHEET);
        if (!late) return;
        observer?.disconnect();
        enter(late, previous);
      });
      observer.observe(root, { childList: true, subtree: true });
    }
    return () => {
      observer?.disconnect();
      const last = root.querySelector<HTMLElement>(SHEET);
      if (!root.isConnected || !last) return;
      const mine = leaving = { ghost: root.cloneNode(true) as HTMLElement, height: last.getBoundingClientRect().height };
      mine.ghost.inert = true;
      mine.ghost.setAttribute("aria-hidden", "true");
      root.parentElement?.append(mine.ghost);
      // The next item mounts in this same commit and takes the copy away. If none does, the sheet is closing.
      queueMicrotask(() => { if (leaving === mine) { leaving = undefined; leave(mine.ghost); } });
    };
  }, []);
  return <span ref={anchor} hidden/>;
}
