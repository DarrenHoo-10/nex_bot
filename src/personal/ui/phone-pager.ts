import { useCallback, useEffect, useLayoutEffect, useRef } from "react";
import { prefersReducedMotion } from "./motion";
import { registerPagerCancel } from "./page-move";
import { syncPhoneChrome } from "./phone-chrome";
import { Spring } from "./spring";

/** `detail` is the position between tabs while the pages move (0 to 1), or null once they have settled. */
export const PAGER_EVENT = "nex-phone-pager";
const PAGES = [".contact-sidebar.is-open", ".cli-app[data-mobile=\"list\"] .cli-side"] as const;
const shown = (node: HTMLElement) => node.isConnected && !node.closest("[inert]");
const publish = (detail: number | null) => window.dispatchEvent(new CustomEvent(PAGER_EVENT, { detail }));

interface Move {
  from: number;
  to: number;
  side: 1 | -1;
  width: number;
  ghost: HTMLElement;
  still: HTMLElement;
  x: Spring;
  page?: HTMLElement;
  observer?: MutationObserver;
  dragging: boolean;
  back: boolean;
  waited: number;
  last: number;
  frame: number;
}

/** The page being left, copied with just enough of its ancestors to keep its styles. */
function ghostOf(page: HTMLElement, body: HTMLElement, titled: boolean) {
  const still = page.cloneNode(true) as HTMLElement;
  // Freeze the leaving page's large title opacity so updating data-titled for the incoming page never makes it flash.
  const dstTitle = still.querySelector<HTMLElement>(".phone-title");
  if (dstTitle) dstTitle.style.opacity = titled ? "0" : "1";
  let outer = still;
  for (let node = page.parentElement; node && node !== body; node = node.parentElement) {
    const shell = node.cloneNode(false) as HTMLElement;
    shell.style.background = "none";
    shell.append(outer);
    outer = shell;
  }
  outer.inert = true;
  outer.setAttribute("aria-hidden", "true");
  outer.dataset.pagerGhost = "1";
  // Above .contact-sidebar (z-index: 60), below top/bottom bars (z-index: 64-65).
  Object.assign(outer.style, { position: "absolute", inset: "0", pointerEvents: "none", zIndex: "61" });
  body.append(outer);
  still.scrollTop = page.scrollTop;
  still.style.willChange = "transform";
  return { outer, still };
}

/** Bot and Agent lie side by side. A swipe carries both under the finger; a tap sends them the same way.
 * One spring drives the pages and the tab bar, and a new touch takes over at once. */
export function usePhonePager(root: HTMLElement | null, enabled: boolean, index: number, select: (index: number) => void) {
  const now = useRef({ index, select });
  useLayoutEffect(() => { now.current = { index, select }; }, [index, select]);
  const move = useRef<Move | null>(null);
  const edgeAnim = useRef<Animation | null>(null);

  const paint = useCallback((m: Move) => {
    const x = m.x.value;
    m.still.style.transform = `translate3d(${-m.side * x}px, 0, 0)`;
    if (m.page) m.page.style.transform = `translate3d(${m.side * (m.width - x)}px, 0, 0)`;
    publish(m.from + m.side * (x / m.width));
  }, []);

  const attachTarget = useCallback((m: Move, body: HTMLElement) => {
    if (m.page?.isConnected && shown(m.page)) return true;
    if (m.page) {
      m.page.style.removeProperty("transform");
      m.page.style.removeProperty("will-change");
      m.page = undefined;
    }
    const found = [...body.querySelectorAll<HTMLElement>(PAGES[m.to]!)].find(node => !m.ghost.contains(node) && shown(node));
    if (!found) return false;
    m.page = found;
    found.style.willChange = "transform";
    paint(m);
    m.observer?.disconnect();
    m.observer = undefined;
    return true;
  }, [paint]);

  const end = useCallback(() => {
    edgeAnim.current?.cancel();
    edgeAnim.current = null;
    const m = move.current;
    const body = root?.querySelector<HTMLElement>(":scope > .nex-app-body");
    if (m) {
      move.current = null;
      cancelAnimationFrame(m.frame);
      m.observer?.disconnect();
      if (m.page) {
        m.page.style.removeProperty("transform");
        m.page.style.removeProperty("will-change");
      }
      m.ghost.remove();
      publish(null);
      syncPhoneChrome(false);
    }
    // Never leave stray pager ghosts or leftover transforms behind after rapid interruption.
    if (body) {
      for (const ghost of body.querySelectorAll<HTMLElement>(":scope > [data-pager-ghost]")) ghost.remove();
      for (const sel of PAGES) {
        for (const page of body.querySelectorAll<HTMLElement>(sel)) {
          if (page.style.transform) page.style.removeProperty("transform");
          if (page.style.willChange) page.style.removeProperty("will-change");
        }
      }
    }
  }, [root]);

  const tick = useCallback((time: number) => {
    const m = move.current, body = root?.querySelector<HTMLElement>(":scope > .nex-app-body");
    if (!m || !body) { end(); return; }
    const seconds = Math.min(0.064, Math.max(0, (time - m.last) / 1000));
    m.last = time;
    const target = m.back ? m.from : m.to;
    attachTarget(m, body);
    if (!m.dragging && !m.back && now.current.index !== m.to) {
      now.current.select(m.to);
    }
    if (m.back && m.x.resting) {
      // The old page is home again. Hand over from the copy once the real one is on screen.
      if (now.current.index !== m.from) now.current.select(m.from);
      const real = [...body.querySelectorAll<HTMLElement>(PAGES[m.from]!)].find(node => !m.ghost.contains(node) && shown(node));
      if (real || (m.waited += seconds) > 1) { end(); return; }
    } else if (!m.dragging) {
      // Wait for the next page to exist before sliding to it, but not for long.
      if (m.page || (m.waited += seconds) > 0.5) m.x.step(seconds);
      if (!m.back && m.x.resting && now.current.index === target) { end(); return; }
      if (m.waited > 2.5) { end(); return; }
    }
    paint(m);
    m.frame = requestAnimationFrame(tick);
  }, [root, end, paint, attachTarget]);

  const begin = useCallback((to: number, dragging: boolean) => {
    const body = root?.querySelector<HTMLElement>(":scope > .nex-app-body"), from = now.current.index;
    edgeAnim.current?.cancel();
    edgeAnim.current = null;
    end();
    const page = body && [...body.querySelectorAll<HTMLElement>(PAGES[from]!)].find(shown);
    if (!body || !page || prefersReducedMotion()) { now.current.select(to); return null; }
    const { outer, still } = ghostOf(page, body, root?.hasAttribute("data-titled") === true), width = Math.max(1, body.clientWidth), x = new Spring(0, 300);
    x.target = width;
    const m: Move = { from, to, side: to > from ? 1 : -1, width, ghost: outer, still, x, dragging, back: false, waited: 0, last: performance.now(), frame: 0 };
    move.current = m;
    now.current.select(to);
    paint(m);
    m.frame = requestAnimationFrame(tick);
    return m;
  }, [root, end, paint, tick]);

  // Synchronously position the entering page during React's layout phase so frame 1 is never at x=0.
  useLayoutEffect(() => {
    const m = move.current;
    const body = root?.querySelector<HTMLElement>(":scope > .nex-app-body");
    if (!m || !body) return;
    if (!attachTarget(m, body) && !m.observer && typeof MutationObserver !== "undefined") {
      // Lazy chunk (e.g. first Agent visit inside Suspense) will commit after this layout effect.
      m.observer = new MutationObserver(() => {
        if (move.current === m) attachTarget(m, body);
      });
      m.observer.observe(body, { childList: true, subtree: true });
    }
  }, [root, index, attachTarget]);

  useEffect(() => registerPagerCancel(end), [end]);

  useEffect(() => {
    if (!root || !enabled) { end(); return; }
    let touch: {
      id: number;
      x: number;
      y: number;
      lock?: "page" | "edge";
      at: number;
      lastX: number;
      speed: number;
      page?: HTMLElement;
      catchMove?: boolean;
      startValue: number;
    } | null = null;
    let swallow = 0;

    const sideways = (node: Element | null) => {
      for (; node && node !== root; node = node.parentElement) {
        if (node.scrollWidth > node.clientWidth + 4 && /auto|scroll/.test(getComputedStyle(node).overflowX)) return true;
      }
      return false;
    };

    const down = (event: PointerEvent) => {
      swallow = 0;
      const target = event.target as Element | null;
      // The leading edge belongs to the browser's own back gesture.
      if (touch || (event.pointerType === "mouse" && event.button !== 0) || event.clientX < 22) return;
      if (target?.closest("input, textarea, [contenteditable], .workspace-bottom-dock, .workspace-tabs-top") || sideways(target)) return;
      const activeMove = move.current;
      if (activeMove && !activeMove.dragging && target?.closest(".nex-app-body")) {
        touch = { id: event.pointerId, x: event.clientX, y: event.clientY, at: event.timeStamp, lastX: event.clientX, speed: 0, catchMove: true, startValue: activeMove.x.value };
        return;
      }
      const page = target?.closest<HTMLElement>(PAGES.join(","));
      if (!page || !shown(page)) return;
      touch = { id: event.pointerId, x: event.clientX, y: event.clientY, at: event.timeStamp, lastX: event.clientX, speed: 0, page, startValue: 0 };
    };

    const moveTo = (event: PointerEvent) => {
      if (!touch || touch.id !== event.pointerId) return;
      const dx = event.clientX - touch.x, dy = event.clientY - touch.y;
      if (!touch.lock) {
        if (Math.abs(dy) > 10 && Math.abs(dy) >= Math.abs(dx)) { touch = null; return; }
        if (Math.abs(dx) < 14 || Math.abs(dx) <= Math.abs(dy) * 1.5) return;
        const activeMove = move.current;
        if (touch.catchMove && activeMove && !activeMove.dragging) {
          touch.lock = "page";
          touch.x = event.clientX;
          touch.startValue = activeMove.x.value;
          activeMove.dragging = true;
          activeMove.x.velocity = 0;
          try { root.setPointerCapture(event.pointerId); } catch { /* released already */ }
        } else {
          const to = now.current.index + (dx < 0 ? 1 : -1);
          if (!PAGES[to] && prefersReducedMotion()) { touch = null; return; }
          touch.lock = PAGES[to] ? "page" : "edge";
          touch.x = event.clientX;
          touch.startValue = 0;
          try { root.setPointerCapture(event.pointerId); } catch { /* released already */ }
          if (touch.lock === "page" && !begin(to, true)) { touch = null; return; }
        }
      }
      const dt = Math.max(1, event.timeStamp - touch.at);
      touch.speed = touch.speed * 0.6 + ((event.clientX - touch.lastX) / dt) * 1000 * 0.4;
      touch.at = event.timeStamp; touch.lastX = event.clientX;
      const travel = event.clientX - touch.x;
      if (touch.lock === "edge") {
        edgeAnim.current?.cancel();
        edgeAnim.current = null;
        if (touch.page) touch.page.style.transform = `translate3d(${travel * 0.22}px, 0, 0)`;
        return;
      }
      const m = move.current;
      if (m?.dragging) m.x.value = Math.max(0, Math.min(m.width, touch.startValue - m.side * travel));
    };

    const up = (event: PointerEvent) => {
      const state = touch;
      if (!state || state.id !== event.pointerId) return;
      touch = null;
      if (!state.lock) return;
      swallow = event.timeStamp;
      if (state.lock === "edge") {
        const page = state.page;
        if (!page) return;
        const from = page.style.transform;
        page.style.removeProperty("transform");
        if (!prefersReducedMotion() && from) {
          edgeAnim.current?.cancel();
          const anim = page.animate?.([{ transform: from }, { transform: "none" }], { duration: 360, easing: "cubic-bezier(.32, .72, 0, 1)" }) ?? null;
          edgeAnim.current = anim;
          if (anim) anim.onfinish = anim.oncancel = () => { if (edgeAnim.current === anim) edgeAnim.current = null; };
        }
        return;
      }
      const m = move.current;
      if (!m) return;
      const speed = -m.side * state.speed;
      m.dragging = false;
      m.back = event.type === "pointercancel" || m.x.value + speed * 0.18 < m.width * 0.4;
      m.x.velocity = speed;
      m.x.target = m.back ? 0 : m.width;
      m.waited = 0;
      if (!m.back && now.current.index !== m.to) now.current.select(m.to);
    };

    const click = (event: MouseEvent) => {
      if (swallow && event.timeStamp - swallow < 400) {
        event.preventDefault();
        event.stopPropagation();
      }
      swallow = 0;
    };

    root.addEventListener("pointerdown", down);
    root.addEventListener("pointermove", moveTo);
    root.addEventListener("pointerup", up);
    root.addEventListener("pointercancel", up);
    root.addEventListener("click", click, true);
    return () => {
      root.removeEventListener("pointerdown", down);
      root.removeEventListener("pointermove", moveTo);
      root.removeEventListener("pointerup", up);
      root.removeEventListener("pointercancel", up);
      root.removeEventListener("click", click, true);
      edgeAnim.current?.cancel();
      edgeAnim.current = null;
      end();
    };
  }, [root, enabled, begin, end]);

  return useCallback((to: number) => {
    if (!enabled) { now.current.select(to); return; }
    const m = move.current;
    if (!m && to === now.current.index) {
      // Tapping the already-active tab (dock expanded) smoothly scrolls the list back to top.
      const body = root?.querySelector<HTMLElement>(":scope > .nex-app-body");
      const activePage = body && [...body.querySelectorAll<HTMLElement>(PAGES[to]!)].find(shown);
      if (activePage && activePage.scrollTop > 0) {
        activePage.scrollTo({ top: 0, behavior: prefersReducedMotion() ? "auto" : "smooth" });
      }
      now.current.select(to);
      return;
    }
    // Changing your mind mid-way turns the same move around.
    if (m && !m.dragging) {
      const wantBack = to === m.from;
      if (wantBack !== m.back) {
        m.back = wantBack;
        m.x.target = m.back ? 0 : m.width;
        m.waited = 0;
        if (!m.back && now.current.index !== m.to) now.current.select(m.to);
      }
      return;
    }
    if (m) return;
    begin(to, false);
  }, [root, enabled, begin]);
}
