// Shared interaction primitives for the Tone redesign (docs/plans/2026-12-16-tone-ui-redesign.md §3):
// a segmented control whose one thumb stretches between options, a hover highlight that glides
// between rows, text that rolls when it changes, a live elapsed timer and the theme reveal.
// Styles live in ../motion.css. Every effect falls back to an instant change under reduced motion.
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { flushSync } from "react-dom";
import { cn } from "./cn";

export const prefersReducedMotion = () => typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true;

export interface SegmentOption<T extends string> {
  value: T;
  label: ReactNode;
  /** Accessible name when the label is an icon or carries a count. */
  ariaLabel?: string;
  title?: string;
  disabled?: boolean;
  /** Extra attributes for the option's button, e.g. `data-tab` for existing hooks. */
  data?: Record<`data-${string}`, string>;
}

/** Options share one raised thumb that stretches across to the chosen option (480ms, tactile curve). */
export function SegmentedControl<T extends string>({ options, value, onChange, label, className, vertical = false, disabled = false }: {
  options: readonly SegmentOption<T>[];
  value: T;
  onChange(value: T, event: React.MouseEvent<HTMLButtonElement>): void;
  label: string;
  className?: string;
  vertical?: boolean;
  disabled?: boolean;
}) {
  const host = useRef<HTMLDivElement>(null), thumb = useRef<HTMLSpanElement>(null);
  const placed = useRef<{ x: number; y: number; w: number; h: number }>(undefined);
  useLayoutEffect(() => {
    const root = host.current, glider = thumb.current;
    if (!root || !glider) return;
    const place = (animate: boolean) => {
      const target = [...root.querySelectorAll<HTMLElement>(":scope > button")].find(button => button.dataset.value === value);
      if (!target) { glider.style.opacity = "0"; placed.current = undefined; return; }
      const next = { x: target.offsetLeft, y: target.offsetTop, w: target.offsetWidth, h: target.offsetHeight };
      const from = placed.current;
      placed.current = next;
      Object.assign(glider.style, { opacity: "1", width: `${next.w}px`, height: `${next.h}px`, transform: `translate(${next.x}px, ${next.y}px)` });
      if (!animate || !from || (from.x === next.x && from.y === next.y) || prefersReducedMotion() || typeof glider.animate !== "function") return;
      // Stretch over both options, then settle on the new one.
      const start = vertical ? Math.min(from.y, next.y) : Math.min(from.x, next.x);
      const end = vertical ? Math.max(from.y + from.h, next.y + next.h) : Math.max(from.x + from.w, next.x + next.w);
      const frame = (x: number, y: number, w: number, h: number) => ({ transform: `translate(${x}px, ${y}px)`, width: `${w}px`, height: `${h}px` });
      glider.animate([
        frame(from.x, from.y, from.w, from.h),
        { ...(vertical ? frame(next.x, start, next.w, end - start) : frame(start, next.y, end - start, next.h)), offset: 0.42 },
        frame(next.x, next.y, next.w, next.h),
      ], { duration: 480, easing: "cubic-bezier(.22,1.08,.36,1)" });
    };
    place(true);
    if (typeof ResizeObserver === "undefined") return;
    const resize = new ResizeObserver(() => place(false));
    resize.observe(root);
    return () => resize.disconnect();
  }, [value, options, vertical]);
  return (
    <div ref={host} className={cn("seg", vertical && "seg-vertical", className)} role="group" aria-label={label}>
      <span ref={thumb} className="seg-thumb" aria-hidden="true"/>
      {options.map(option => (
        <button key={option.value} type="button" data-value={option.value} aria-pressed={option.value === value}
          aria-label={option.ariaLabel} title={option.title} disabled={disabled || option.disabled} {...option.data} onClick={event => onChange(option.value, event)}>
          {option.label}
        </button>
      ))}
    </div>
  );
}

/** Uncontrolled SegmentedControl backed by a hidden `<input>` for native `FormData` forms. */
export function FormSegmented<T extends string>({ name, defaultValue, options, label, className, disabled = false }: {
  name: string;
  defaultValue: T;
  options: readonly SegmentOption<T>[];
  label: string;
  className?: string;
  disabled?: boolean;
}) {
  const [value, setValue] = useState<T>(defaultValue);
  useEffect(() => { setValue(defaultValue); }, [defaultValue]);
  return <>
    <input type="hidden" name={name} value={value}/>
    <SegmentedControl<T> className={className} label={label} options={options} value={value} disabled={disabled} onChange={(next) => setValue(next)}/>
  </>;
}

/** Fired (bubbling) on a row to move the hover lens there, e.g. by ↑↓ in a result list. */
export const LENS_PLACE = "lens-place";

/** One highlight glides between hovered rows instead of each row flashing. Mouse only; the selected
 * row keeps its own raised style. Render `lens` inside `host`, which becomes the positioning box. */
export function useHoverLens(host: RefObject<HTMLElement | null>, lens: RefObject<HTMLElement | null>, selector: string) {
  useEffect(() => {
    const root = host.current, glow = lens.current;
    if (!root || !glow || !window.matchMedia?.("(hover: hover) and (pointer: fine)").matches) return;
    root.classList.add("has-lens");
    let current: Element | null = null;
    const hide = () => { current = null; glow.removeAttribute("data-on"); };
    const move = (event: PointerEvent) => {
      if (event.pointerType !== "mouse") return;
      const row = event.target instanceof Element ? event.target.closest(selector) : null;
      if (!row || !root.contains(row) || row.matches(".is-selected, [aria-current='page'], [aria-current='true'], :has(> [aria-current='true'])")) { hide(); return; }
      place(row);
    };
    // Keyboard navigation moves the same highlight: the list fires LENS_PLACE on its active row.
    const pick = (event: Event) => {
      const row = event.target instanceof Element ? event.target.closest(selector) : null;
      if (row && root.contains(row)) place(row);
    };
    const place = (row: Element) => {
      if (row === current) return;
      const fresh = current === null;
      current = row;
      const box = root.getBoundingClientRect(), rect = row.getBoundingClientRect();
      // A fresh entry appears in place; moves between rows glide.
      glow.style.transition = fresh ? "opacity 160ms var(--ease-out)" : "";
      glow.style.transform = `translate(${rect.left - box.left + root.scrollLeft}px, ${rect.top - box.top + root.scrollTop}px)`;
      glow.style.width = `${rect.width}px`;
      glow.style.height = `${rect.height}px`;
      glow.setAttribute("data-on", "");
    };
    root.addEventListener("pointerover", move);
    root.addEventListener(LENS_PLACE, pick);
    root.addEventListener("pointerleave", hide);
    root.addEventListener("scroll", hide, true);
    root.addEventListener("pointerdown", hide);
    return () => {
      root.classList.remove("has-lens");
      root.removeEventListener("pointerover", move);
      root.removeEventListener(LENS_PLACE, pick);
      root.removeEventListener("pointerleave", hide);
      root.removeEventListener("scroll", hide, true);
      root.removeEventListener("pointerdown", hide);
    };
  }, [host, lens, selector]);
}

/** Text that rolls up to its next value: the old line leaves upward as the new one arrives
 * (`down` reverses it, e.g. when stepping back). The leaving line is drawn from `data-out`,
 * so the element's text is only ever the current value. */
export function RollText({ text, className, title, down = false }: { text: string; className?: string; title?: string; down?: boolean }) {
  const [roll, setRoll] = useState({ text, previous: undefined as string | undefined, serial: 0 });
  if (roll.text !== text) setRoll({ text, previous: roll.text, serial: roll.serial + 1 });
  useEffect(() => {
    if (roll.previous === undefined) return;
    const timer = setTimeout(() => setRoll(current => current.serial === roll.serial ? { ...current, previous: undefined } : current), 320);
    return () => clearTimeout(timer);
  }, [roll.serial, roll.previous]);
  return (
    <span className={cn("roll", className)} data-out={roll.previous} data-dir={down ? "down" : undefined} title={title}>
      <span key={roll.serial} className={roll.serial ? "in" : undefined}>{text}</span>
    </span>
  );
}

export function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600), minutes = Math.floor(total / 60) % 60, seconds = total % 60;
  const pad = (value: number) => String(value).padStart(2, "0");
  return hours ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

/** m:ss since `startedAt`, ticking each second while running and frozen at `endedAt` after. */
export function useElapsed(startedAt: number | undefined, running: boolean, endedAt?: number): string | undefined {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!running) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [running]);
  if (!startedAt) return undefined;
  return formatElapsed((running ? now : endedAt ?? now) - startedAt);
}

type TransitionDocument = Document & { startViewTransition?(update: () => void): { ready: Promise<void>; finished: Promise<void> } };

/** The new palette expands in a circle from the control that was pressed. Transitions are frozen
 * for the swap so the whole screen does not cross-fade colour by colour. */
export function revealTheme(apply: () => void, origin?: { x: number; y: number }) {
  const doc = document as TransitionDocument;
  if (!doc.startViewTransition || prefersReducedMotion()) { apply(); return; }
  const x = origin?.x ?? window.innerWidth / 2, y = origin?.y ?? window.innerHeight / 2;
  const radius = Math.hypot(Math.max(x, window.innerWidth - x), Math.max(y, window.innerHeight - y));
  const root = document.documentElement;
  root.classList.add("theme-reveal");
  const transition = doc.startViewTransition(() => flushSync(apply));
  transition.ready.then(() => {
    root.animate({ clipPath: [`circle(0px at ${x}px ${y}px)`, `circle(${radius}px at ${x}px ${y}px)`] },
      { duration: 460, easing: "cubic-bezier(.16,1,.3,1)", pseudoElement: "::view-transition-new(root)" });
  }).catch(() => {});
  transition.finished.finally(() => root.classList.remove("theme-reveal")).catch(() => {});
}

/** The centre of the element that triggered an event, for revealTheme. */
export function eventOrigin(event: { currentTarget: EventTarget | null }) {
  if (!(event.currentTarget instanceof Element)) return undefined;
  const rect = event.currentTarget.getBoundingClientRect();
  return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
}
