import { useLayoutEffect } from "react";
import { isTextInput } from "./keep-keyboard";

const PAGES = '.contact-sidebar.is-open, .cli-app[data-mobile="list"] .cli-side';
/** Travel before the bars react, so a small correction of the thumb does nothing. */
const TRAVEL = 28;
/** Dispatched after a list mounts/restores scroll or the pager settles, so chrome recalculates from the live list. */
export const CHROME_SYNC_EVENT = "nex-phone-chrome-sync";

export function syncPhoneChrome(unfold = false) {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent<{ unfold: boolean }>(CHROME_SYNC_EVENT, { detail: { unfold } }));
}

function isVisiblePage(node: HTMLElement) {
  return node.isConnected && !node.closest("[inert]");
}

/** Phone lists drive their bars: the large title gives way to the inline one, and scrolling down folds the tab bar.
 * Writes attributes on the shell; React does not render while the list moves. */
export function usePhoneChrome(root: HTMLElement | null, enabled: boolean, page: string) {
  useLayoutEffect(() => {
    if (!root || !enabled) {
      root?.removeAttribute("data-scrolled");
      root?.removeAttribute("data-titled");
      root?.removeAttribute("data-folded");
      root?.removeAttribute("data-keyboard");
      root?.style.removeProperty("--pull");
      return;
    }
    let from = 0, last = 0, frame = 0, kbTimer = 0;
    let observer: MutationObserver | undefined;

    const source = () => [...root.querySelectorAll<HTMLElement>(PAGES)].find(isVisiblePage);

    const syncFrom = (node: HTMLElement | undefined, unfold: boolean) => {
      cancelAnimationFrame(frame);
      frame = 0;
      const y = node?.scrollTop ?? 0;
      root.toggleAttribute("data-scrolled", y > 2);
      root.toggleAttribute("data-titled", y > 38);
      root.style.setProperty("--pull", String(Math.max(0, Math.min(80, -y))));
      if (unfold || !node || y < 12) {
        root.removeAttribute("data-folded");
        from = last = Math.max(0, y);
      } else {
        from = last = y;
      }
    };

    const applyScroll = (node: HTMLElement) => {
      frame = 0;
      if (!node.isConnected || !isVisiblePage(node)) return;
      const y = node.scrollTop;
      root.toggleAttribute("data-scrolled", y > 2);
      root.toggleAttribute("data-titled", y > 38);
      // Pulling past the top stretches the title a little, as the system's does.
      root.style.setProperty("--pull", String(Math.max(0, Math.min(80, -y))));
      if (y < 12) { root.removeAttribute("data-folded"); from = last = Math.max(0, y); return; }
      const end = node.scrollHeight - node.clientHeight;
      if (y > end) return;
      if ((y > last) !== (last > from)) from = last;
      last = y;
      if (y - from > TRAVEL) root.setAttribute("data-folded", "");
      else if (from - y > TRAVEL) root.removeAttribute("data-folded");
    };

    const onScroll = (event: Event) => {
      const target = event.target;
      if (!(target instanceof HTMLElement) || !target.matches(PAGES) || !isVisiblePage(target)) return;
      if (!frame) frame = requestAnimationFrame(() => applyScroll(target));
    };

    const onSync = (event: Event) => {
      const unfold = (event as CustomEvent<{ unfold?: boolean }>).detail?.unfold === true;
      syncFrom(source(), unfold);
    };

    const updateKeyboard = () => {
      const textFocused = isTextInput(document.activeElement);
      const vv = window.visualViewport;
      const shrunk = vv ? window.innerHeight - vv.height > 120 : false;
      root.toggleAttribute("data-keyboard", textFocused || shrunk);
    };
    const onFocusIn = () => {
      window.clearTimeout(kbTimer);
      kbTimer = 0;
      updateKeyboard();
    };
    const onFocusOut = () => {
      window.clearTimeout(kbTimer);
      kbTimer = window.setTimeout(() => { kbTimer = 0; updateKeyboard(); }, 0);
    };

    root.addEventListener("scroll", onScroll, { capture: true, passive: true });
    window.addEventListener(CHROME_SYNC_EVENT, onSync);
    document.addEventListener("focusin", onFocusIn, true);
    document.addEventListener("focusout", onFocusOut, true);
    window.visualViewport?.addEventListener("resize", updateKeyboard);

    const initial = source();
    syncFrom(initial, true);
    updateKeyboard();

    // If the target list is still mounting (e.g. lazy Agent chunk in startTransition),
    // sync the moment it appears before the browser paints it.
    if (!initial && typeof MutationObserver !== "undefined") {
      const body = root.querySelector<HTMLElement>(":scope > .nex-app-body") ?? root;
      observer = new MutationObserver(() => {
        const ready = source();
        if (!ready) return;
        observer?.disconnect();
        observer = undefined;
        syncFrom(ready, true);
      });
      observer.observe(body, { childList: true, subtree: true });
    }

    return () => {
      observer?.disconnect();
      root.removeEventListener("scroll", onScroll, { capture: true });
      window.removeEventListener(CHROME_SYNC_EVENT, onSync);
      document.removeEventListener("focusin", onFocusIn, true);
      document.removeEventListener("focusout", onFocusOut, true);
      window.visualViewport?.removeEventListener("resize", updateKeyboard);
      cancelAnimationFrame(frame);
      window.clearTimeout(kbTimer);
    };
  }, [root, enabled, page]);
}
