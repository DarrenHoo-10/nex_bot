// Phone navigation layer: a tab bar, one button for starting things, and one attached accessory for what matters now.
// It follows the system's pattern (Music's mini player): scrolling down folds the tabs and brings the accessory inline.
import { useCallback, useEffect, useLayoutEffect, useRef, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { prefersReducedMotion } from "../ui/motion";
import { PAGER_EVENT } from "../ui/phone-pager";
import { Spring } from "../ui/spring";

export interface PhoneTab<T extends string> { value: T; label: string; icon: ReactNode; badge?: string; badgeTestId?: string; ariaLabel: string }

export const TAB_WIDTH = 84;

export function PhoneDock<T extends string>({ tabs, value, onSelect, create, accessory }: {
  tabs: readonly PhoneTab<T>[];
  value: T;
  onSelect(value: T): void;
  create?: ReactNode;
  accessory?: ReactNode;
}) {
  const host = useRef<HTMLDivElement>(null), thumb = useRef<HTMLSpanElement>(null);
  const index = Math.max(0, tabs.findIndex(tab => tab.value === value));
  const motion = useRef({ x: new Spring(index * TAB_WIDTH), frame: 0, last: 0 });
  const drag = useRef<{ id: number; startX: number; offset: number; moved: boolean } | null>(null);
  const swallowClick = useRef(false);

  const paint = () => { if (thumb.current) thumb.current.style.transform = `translate3d(${motion.current.x.value}px, 0, 0)`; };
  const run = useCallback(() => {
    const m = motion.current;
    if (prefersReducedMotion()) { m.x.snap(); paint(); return; }
    if (m.frame) return;
    m.last = performance.now();
    const tick = (now: number) => {
      m.x.step((now - m.last) / 1000);
      m.last = now;
      const done = m.x.resting && !drag.current?.moved;
      if (done) m.x.snap();
      paint();
      m.frame = done ? 0 : requestAnimationFrame(tick);
    };
    m.frame = requestAnimationFrame(tick);
  }, []);
  const carried = useRef(false);
  useLayoutEffect(() => { if (carried.current) return; motion.current.x.target = index * TAB_WIDTH; run(); }, [index, run]);
  // While the pages move, the thumb moves with them.
  useEffect(() => {
    const follow = (event: Event) => {
      const at = (event as CustomEvent<number | null>).detail, m = motion.current;
      carried.current = at !== null;
      if (at === null || drag.current?.moved) return;
      cancelAnimationFrame(m.frame); m.frame = 0;
      m.x.snap(at * TAB_WIDTH); paint();
    };
    window.addEventListener(PAGER_EVENT, follow);
    return () => window.removeEventListener(PAGER_EVENT, follow);
  }, []);
  useLayoutEffect(() => { paint(); const m = motion.current; return () => { cancelAnimationFrame(m.frame); m.frame = 0; }; }, []);

  const folded = () => host.current?.closest(".nex-app-shell")?.hasAttribute("data-folded") === true;
  const unfold = () => host.current?.closest(".nex-app-shell")?.removeAttribute("data-folded");
  const onPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    swallowClick.current = false;
    if (folded() || (event.pointerType === "mouse" && event.button !== 0)) return;
    drag.current = { id: event.pointerId, startX: event.clientX, offset: index * TAB_WIDTH, moved: false };
  };
  const onPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const state = drag.current;
    if (!state || state.id !== event.pointerId) return;
    const dx = event.clientX - state.startX;
    if (!state.moved && Math.abs(dx) < 8) return;
    if (!state.moved) { state.moved = true; host.current?.setAttribute("data-dragging", ""); try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* released already */ } }
    const end = (tabs.length - 1) * TAB_WIDTH, raw = state.offset + dx;
    // Past either end it resists.
    motion.current.x.target = raw < 0 ? raw * 0.2 : raw > end ? end + (raw - end) * 0.2 : raw;
    run();
  };
  const release = (event: ReactPointerEvent<HTMLDivElement>, cancelled: boolean) => {
    const state = drag.current;
    if (!state || state.id !== event.pointerId) return;
    drag.current = null;
    host.current?.removeAttribute("data-dragging");
    if (!state.moved) return;
    swallowClick.current = true;
    const m = motion.current.x, landing = Math.round((m.value + m.velocity * 0.1) / TAB_WIDTH);
    const next = cancelled ? index : Math.max(0, Math.min(tabs.length - 1, landing));
    m.target = next * TAB_WIDTH;
    run();
    if (next !== index) onSelect(tabs[next]!.value);
  };

  return <div ref={host} className="phone-dock">
    <div className="phone-accessory">{accessory}</div>
    <div className="phone-tabbar" role="group" aria-label="切换 Bot 或 Agent" data-index={index}
      onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={event => release(event, false)} onPointerCancel={event => release(event, true)}>
      <div className="phone-tabbar-row">
        <span ref={thumb} className="phone-tabbar-thumb" aria-hidden="true"/>
        {tabs.map(tab => <button key={tab.value} type="button" className={`phone-tab${tab.value === value ? " is-active" : ""}`}
          data-tab={tab.value} aria-label={tab.ariaLabel} aria-current={tab.value === value ? "page" : undefined}
          onClick={() => {
            if (swallowClick.current) { swallowClick.current = false; return; }
            // Folded, the bar is one button: it only opens the bar again.
            if (folded()) { unfold(); return; }
            onSelect(tab.value);
          }}>
          <span className="phone-tab-icon">{tab.icon}{tab.badge ? <b className="phone-tab-badge" data-testid={tab.badgeTestId}>{tab.badge}</b> : null}</span>
          <span className="phone-tab-label">{tab.label}</span>
        </button>)}
      </div>
    </div>
    {create}
  </div>;
}
