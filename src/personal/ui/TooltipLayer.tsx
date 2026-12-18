import { useEffect } from "react";
import "./tooltip.css";

const TOUCH_GUARD_MS = 1000;
const NAV_KEYS = new Set(["Tab", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End"]);

function isTouchOnly() {
  return Boolean(window.matchMedia?.("(any-hover: none)").matches);
}

function titleOwner(target: EventTarget | null) {
  return target instanceof Element ? target.closest("[title], [data-nb-title]") : null;
}

function position(tooltip: HTMLElement, anchor: Element) {
  const rect = anchor.getBoundingClientRect();
  const left = rect.left + (rect.width - tooltip.offsetWidth) / 2;
  const above = rect.top - tooltip.offsetHeight - 6;
  tooltip.style.left = `${Math.max(8, Math.min(left, window.innerWidth - tooltip.offsetWidth - 8))}px`;
  tooltip.style.top = `${above >= 8 ? above : rect.bottom + 6}px`;
}

/** Delegate to the document so controls in dialogs and portals share one tooltip and delay. */
export function TooltipLayer() {
  useEffect(() => {
    const tooltip = document.createElement("div");
    tooltip.className = "nb-tooltip";
    tooltip.setAttribute("role", "tooltip");
    if (typeof tooltip.showPopover === "function") tooltip.setAttribute("popover", "manual");

    let active: Element | null = null;
    let temporaryLabel: string | null = null;
    let keyboardFocus = false;
    let lastTouchAt = -Infinity;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let lastHidden = -Infinity;
    const stashed: Element[] = [];

    function hide() {
      clearTimeout(timer);
      observer.disconnect();
      if (tooltip.isConnected) {
        lastHidden = Date.now();
        tooltip.hidePopover?.();
        tooltip.remove();
      }
      if (active && temporaryLabel !== null && active.getAttribute("aria-label") === temporaryLabel) {
        active.removeAttribute("aria-label");
      }
      for (const node of stashed) {
        const title = node.getAttribute("data-nb-title");
        if (title !== null && !node.hasAttribute("title")) node.setAttribute("title", title);
        node.removeAttribute("data-nb-title");
      }
      stashed.length = 0;
      active = null;
      temporaryLabel = null;
    }

    function show() {
      if (!active?.isConnected) { hide(); return; }
      tooltip.textContent = active.getAttribute("data-nb-title");
      tooltip.dataset.dark = active.closest("[data-dark]")?.getAttribute("data-dark") ?? "0";
      document.body.append(tooltip);
      tooltip.showPopover?.();
      position(tooltip, active);
    }

    // A status can change or be unmounted while the pointer is stationary.
    const observer = new MutationObserver(() => {
      if (!active?.isConnected) { hide(); return; }
      const next = active.getAttribute("title");
      if (next === null) return;
      if (!next.trim()) { hide(); return; }
      active.setAttribute("data-nb-title", next);
      active.removeAttribute("title");
      if (temporaryLabel !== null && active.getAttribute("aria-label") === temporaryLabel) {
        temporaryLabel = next;
        active.setAttribute("aria-label", next);
      }
      if (tooltip.isConnected) {
        tooltip.textContent = next;
        position(tooltip, active);
      }
    });

    function enter(owner: Element | null, fromFocus = false) {
      if (owner === active) return;
      hide();
      const title = owner?.getAttribute("title");
      if (!owner || !title?.trim()) return;
      active = owner;
      // Browsers inherit a missing title from ancestors, including nested icon buttons.
      for (let node: Element | null = owner; node; node = node.parentElement) {
        const text = node.getAttribute("title");
        if (text) {
          node.setAttribute("data-nb-title", text);
          node.removeAttribute("title");
          stashed.push(node);
        }
        observer.observe(node, { childList: true, attributeFilter: ["title"] });
      }
      const visibleText = owner instanceof HTMLElement ? owner.innerText ?? owner.textContent : owner.textContent;
      if (!owner.hasAttribute("aria-label") && !visibleText?.trim()) {
        temporaryLabel = title;
        owner.setAttribute("aria-label", title);
      }
      if (fromFocus || Date.now() - lastHidden <= 300) show();
      else timer = setTimeout(show, 450);
    }

    function markTouch() {
      lastTouchAt = Date.now();
      keyboardFocus = false;
      hide();
    }
    function dismiss() {
      keyboardFocus = false;
      hide();
    }
    function isTouchBlocked() {
      return isTouchOnly() || Date.now() - lastTouchAt < TOUCH_GUARD_MS;
    }
    function over(event: PointerEvent) {
      if (event.pointerType === "touch") { markTouch(); return; }
      keyboardFocus = false;
      if (event.pointerType !== "mouse" || isTouchBlocked()) { hide(); return; }
      enter(titleOwner(event.target));
    }
    function focus(event: FocusEvent) {
      const fromKeyboard = keyboardFocus;
      keyboardFocus = false;
      if (!fromKeyboard || isTouchBlocked()) { hide(); return; }
      enter(titleOwner(event.target), true);
    }
    function leave(event: PointerEvent | FocusEvent) {
      if (active && titleOwner(event.target) === active && titleOwner(event.relatedTarget) !== active) hide();
    }
    function down(event: PointerEvent) {
      if (event.pointerType !== "mouse") markTouch();
      else dismiss();
    }
    function keydown(event: KeyboardEvent) {
      if (event.key === "Escape") { dismiss(); return; }
      keyboardFocus = !isTouchOnly() && NAV_KEYS.has(event.key);
    }

    document.addEventListener("pointerover", over, true);
    document.addEventListener("pointerout", leave, true);
    document.addEventListener("focusin", focus, true);
    document.addEventListener("focusout", leave, true);
    document.addEventListener("pointerdown", down, true);
    document.addEventListener("touchstart", markTouch, { capture: true, passive: true });
    document.addEventListener("touchend", markTouch, { capture: true, passive: true });
    document.addEventListener("click", dismiss, true);
    document.addEventListener("keydown", keydown, true);
    window.addEventListener("scroll", hide, true);
    window.addEventListener("resize", hide);
    window.addEventListener("blur", dismiss);
    return () => {
      document.removeEventListener("pointerover", over, true);
      document.removeEventListener("pointerout", leave, true);
      document.removeEventListener("focusin", focus, true);
      document.removeEventListener("focusout", leave, true);
      document.removeEventListener("pointerdown", down, true);
      document.removeEventListener("touchstart", markTouch, true);
      document.removeEventListener("touchend", markTouch, true);
      document.removeEventListener("click", dismiss, true);
      document.removeEventListener("keydown", keydown, true);
      window.removeEventListener("scroll", hide, true);
      window.removeEventListener("resize", hide);
      window.removeEventListener("blur", dismiss);
      hide();
    };
  }, []);
  return null;
}
