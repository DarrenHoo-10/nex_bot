import { useLayoutEffect, useRef, type RefObject } from "react";
import { shouldPreserveKeyboard } from "../ui/keep-keyboard";

const activePopover = new WeakMap<Document, () => void>();

type Alignment = "start" | "center" | "end";

function alignedLeft(anchor: DOMRect, width: number, align: Alignment) {
  if (align === "end") return anchor.right - width;
  if (align === "center") return anchor.left + (anchor.width - width) / 2;
  return anchor.left;
}

function positionFullContent(el: HTMLElement, anchor: DOMRect, align: Alignment) {
  // Follow keyboard insets; while a browser is pinch-zoomed, keep the layout viewport.
  const visual = window.visualViewport;
  const viewport = visual && visual.scale <= 1 ? visual : null;
  const left = (viewport?.offsetLeft ?? 0) + 12;
  const top = (viewport?.offsetTop ?? 0) + 12;
  const width = Math.max(1, (viewport?.width ?? innerWidth) - 24);
  const height = Math.max(1, (viewport?.height ?? innerHeight) - 24);
  // A card taller than the screen (a phone with its keyboard up) scrolls inside instead of shrinking:
  // the Android client cannot zoom, so a shrunken card was simply too small to read. Same as iOS.
  const natural = el.scrollHeight;
  const tall = natural > height;
  el.style.maxHeight = tall ? `${height}px` : "";
  el.style.overflowY = tall ? "auto" : "";
  const panelWidth = Math.min(el.offsetWidth, width), panelHeight = Math.min(natural, height);
  const above = anchor.top - 6 - panelHeight;
  const below = anchor.bottom + 6;
  const preferredTop = above >= top || below + panelHeight > top + height ? above : below;
  const preferredLeft = alignedLeft(anchor, panelWidth, align);
  el.style.left = `${Math.max(left, Math.min(preferredLeft, left + width - panelWidth))}px`;
  el.style.top = `${Math.max(top, Math.min(preferredTop, top + height - panelHeight))}px`;
}

/**
 * Shows one anchored popover per document, next to its anchor and within the viewport.
 * Opening another popover or activating something outside the panel and its triggers calls `close`.
 */
export function useAnchoredPopover(open: boolean, panel: RefObject<HTMLElement | null>, anchor: () => HTMLElement | null | undefined, inside: () => readonly (Node | null | undefined)[], close: () => void, width: number | "content" | { minWidth?: "anchor"; maxHeight: number; followVisualViewport?: boolean } = 320, align: Alignment = "start", focusPanel = false, layout: "anchored" | "sheet" | "full-content" = "anchored"): void {
  const latest = useRef({ anchor, inside, close });
  latest.current = { anchor, inside, close };
  useLayoutEffect(() => {
    const el = panel.current; if (!open || !el) return;
    const doc = el.ownerDocument;
    const dismiss = () => latest.current.close();
    activePopover.get(doc)?.();
    activePopover.set(doc, dismiss);
    const followVisualViewport = layout === "full-content" || (typeof width === "object" && Boolean(width.followVisualViewport));
    const clearInline = () => {
      if (typeof width === "object" && width.minWidth === "anchor") el.style.minWidth = "";
      el.style.width = ""; el.style.maxHeight = ""; el.style.left = ""; el.style.top = "";
    };
    el.showPopover?.();
    if (focusPanel && !shouldPreserveKeyboard(doc)) el.focus({ preventScroll: true });
    let observer: ResizeObserver | null = null;
    let onResize: (() => void) | null = null;
    if (layout === "sheet") {
      clearInline();
    } else {
      const position = () => {
        const box = latest.current.anchor()?.getBoundingClientRect(); if (!box) return;
        if (typeof width === "number") el.style.width = `${Math.min(width, innerWidth - 24)}px`;
        if (typeof width === "object" && width.minWidth === "anchor") el.style.minWidth = `${Math.min(box.width, innerWidth - 24)}px`;
        if (layout === "full-content") {
          positionFullContent(el, box, align);
          return;
        }
        const cap = typeof width === "object" ? width.maxHeight : Infinity;
        const visual = followVisualViewport ? window.visualViewport : null;
        const viewportHeight = visual && visual.scale <= 1 && visual.height > 0
          ? Math.min(innerHeight, visual.offsetTop + visual.height)
          : innerHeight;
        const below = viewportHeight - box.bottom - 12, above = box.top - 12, down = below >= Math.min(el.scrollHeight, 420, cap) || below >= above;
        el.style.maxHeight = `${Math.min(cap, Math.max(120, down ? below : above))}px`;
        const left = alignedLeft(box, el.offsetWidth, align);
        el.style.left = `${Math.max(12, Math.min(left, innerWidth - el.offsetWidth - 12))}px`;
        el.style.top = `${down ? box.bottom + 6 : Math.max(8, box.top - el.offsetHeight - 6)}px`;
      };
      position();
      observer = new ResizeObserver(position);
      observer.observe(el);
      if (layout === "full-content" || typeof width === "object") {
        const trigger = latest.current.anchor();
        if (trigger) observer.observe(trigger);
      }
      if (followVisualViewport) {
        window.visualViewport?.addEventListener("resize", position);
        window.visualViewport?.addEventListener("scroll", position);
      }
      onResize = position;
      window.addEventListener("resize", position);
    }
    const outside = (event: Event) => {
      const target = event.target as Node;
      // Clicking the native ::backdrop of a top-layer sheet dispatches on the popover element itself.
      if (layout === "sheet" && target === el && "clientX" in event && "clientY" in event) {
        const { clientX, clientY } = event as MouseEvent;
        if (clientX || clientY) {
          const box = el.getBoundingClientRect();
          if (clientX < box.left || clientX > box.right || clientY < box.top || clientY > box.bottom) {
            event.preventDefault();
            event.stopPropagation();
            dismiss();
            return;
          }
        }
      }
      if (!el.contains(target) && !latest.current.inside().some((node) => node?.contains(target))) dismiss();
    };
    // Focus often stays on the trigger, where the panel's own key handler never hears Escape.
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      const active = doc.activeElement;
      dismiss();
      // Leave the caret alone when the user is still typing in the field the panel belongs to.
      if (!active || active === doc.body || el.contains(active)) latest.current.anchor()?.focus({ preventScroll: true });
    };
    doc.addEventListener("pointerdown", outside, true);
    doc.addEventListener("click", outside, true);
    doc.addEventListener("keydown", onKeyDown);
    return () => {
      if (activePopover.get(doc) === dismiss) activePopover.delete(doc);
      observer?.disconnect();
      if (onResize) window.removeEventListener("resize", onResize);
      if (followVisualViewport && onResize) {
        window.visualViewport?.removeEventListener("resize", onResize);
        window.visualViewport?.removeEventListener("scroll", onResize);
      }
      if (layout === "full-content" && onResize) el.style.overflowY = "";
      doc.removeEventListener("pointerdown", outside, true);
      doc.removeEventListener("click", outside, true);
      doc.removeEventListener("keydown", onKeyDown);
      clearInline();
      if (el.isConnected) el.hidePopover?.();
    };
  }, [open, panel, width, align, focusPanel, layout]);
}
