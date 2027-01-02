import { useEffect } from "react";
import { prefersReducedMotion } from "./motion";

const LISTS = ".na-flat, .na-branch, .contact-groups > section";
const SETTLE = "cubic-bezier(.32, .72, 0, 1)";

/** Phone lists: a row that changes place glides there, and a new one fades in, so an update never jumps.
 * Positions are read after React commits and before the browser paints. */
export function usePhoneListMotion(root: HTMLElement | null, enabled: boolean) {
  useEffect(() => {
    if (!root || !enabled || typeof MutationObserver === "undefined") return;
    const places = new WeakMap<Element, Map<Element, number>>();
    const read = (list: Element) => new Map([...list.children].map(node => [node, (node as HTMLElement).offsetTop]));
    const sizes = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(entries => { for (const entry of entries) places.set(entry.target, read(entry.target)); });
    const track = (list: Element) => { if (!places.has(list)) { places.set(list, read(list)); sizes?.observe(list); } };
    root.querySelectorAll(LISTS).forEach(track);
    const observer = new MutationObserver(records => {
      const changed = new Set<Element>();
      for (const { target, addedNodes } of records) {
        if (target instanceof Element && target.matches(LISTS)) changed.add(target);
        for (const node of addedNodes) if (node instanceof Element) { if (node.matches(LISTS)) track(node); node.querySelectorAll(LISTS).forEach(track); }
      }
      const still = prefersReducedMotion() || document.documentElement.dataset.pageMove !== undefined;
      for (const list of changed) {
        const old = places.get(list), now = read(list);
        places.set(list, now);
        if (still || !old?.size || !list.getClientRects().length) continue;
        const kept = [...now.keys()].filter(node => old.has(node)).length;
        // A different list altogether, such as another sort or a search, should simply appear.
        if (kept < now.size / 2) continue;
        for (const [node, top] of now) {
          const from = old.get(node);
          if (from === undefined) node.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 260, easing: "ease-out" });
          // A heading that moves fades into place, so rows do not cross its text.
          else if (Math.abs(from - top) > 1 && node.matches(".na-section-label")) node.animate([{ opacity: 0 }, { opacity: 0, offset: 0.35 }, { opacity: 1 }], { duration: 420, easing: "linear" });
          else if (Math.abs(from - top) > 1 && Math.abs(from - top) < 900) node.animate([{ transform: `translateY(${from - top}px)` }, { transform: "none" }], { duration: 420, easing: SETTLE });
        }
      }
    });
    observer.observe(root, { childList: true, subtree: true });
    return () => { observer.disconnect(); sizes?.disconnect(); };
  }, [root, enabled]);
}

/** Coming back to a list, the row you left is still pressed and lets go. */
export function releaseRow(selector: string) {
  const row = document.querySelector<HTMLElement>(selector);
  if (!row || prefersReducedMotion()) return;
  row.animate?.([{ backgroundColor: getComputedStyle(row).getPropertyValue("--fill").trim() || "rgb(118 118 128 / .24)" }, { backgroundColor: "transparent" }], { duration: 620, easing: "ease-out" });
}
