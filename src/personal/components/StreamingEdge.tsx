import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { prefersReducedMotion } from "../ui/motion";

/** Plays a streamed reply out at a reading pace (after beautifului.dev's Streaming Text). Model
 * deltas often land in bursts; the text shown advances at least ~40 characters a second and drains
 * any backlog within about 0.4s, so bursts read as a steady flow without falling behind. */
export function useStreamReveal(target: string): string {
  const [length, setLength] = useState(0);
  const latest = useRef(target);
  latest.current = target;
  // Without frames to pace by (or with reduced motion) the text shows as it arrives.
  const paced = typeof requestAnimationFrame === "function" && !prefersReducedMotion();
  useEffect(() => {
    if (!paced) return;
    let frame = 0, previous = performance.now(), paint = 0;
    const tick = (now: number) => {
      const elapsed = Math.min(64, now - previous);
      previous = now;
      // About 30 updates a second is smooth enough and halves the Markdown work.
      if (now - paint >= 32) {
        paint = now;
        setLength((current) => {
          const goal = latest.current.length;
          if (current >= goal) return goal;
          const backlog = goal - current;
          const step = Math.max(1, Math.round(Math.max(40, backlog / 0.4) * Math.max(elapsed, 32) / 1000));
          return Math.min(goal, current + step);
        });
      }
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [paced]);
  if (!paced || length >= target.length) return target;
  // Never cut a surrogate pair in half.
  const end = /[\uDC00-\uDFFF]/.test(target[length] ?? "") ? length + 1 : length;
  return target.slice(0, end);
}

/** A steady caret after the newest word (plan §3). It is an overlay measured from the rendered text
 * after each update, so the Markdown React renders is never split or touched. Place it last inside
 * the bubble. When the text stops arriving it blinks twice and goes. */
export function StreamingEdge({ text }: { text: string }) {
  const edge = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const mark = edge.current, bubble = mark?.parentElement;
    if (!mark || !bubble) return;
    const hide = () => mark.removeAttribute("data-on");
    const walker = document.createTreeWalker(bubble, NodeFilter.SHOW_TEXT);
    let last: Text | undefined;
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (!mark.contains(node) && /\S/.test(node.nodeValue ?? "")) last = node as Text;
    }
    if (!last) { hide(); return; }
    let end = last.length;
    while (end > 0 && /\s/.test(last.data[end - 1] ?? "")) end--;
    const range = document.createRange();
    if (typeof range.getClientRects !== "function") { hide(); return; }
    range.setStart(last, Math.max(0, end - 1));
    range.setEnd(last, end);
    const rects = range.getClientRects();
    const glyph = rects[rects.length - 1];
    if (!glyph) { hide(); return; }
    const box = bubble.getBoundingClientRect();
    mark.style.transform = `translate(${glyph.right - box.left}px, ${glyph.top - box.top}px)`;
    mark.style.height = `${glyph.height}px`;
    mark.setAttribute("data-on", "");
    mark.removeAttribute("data-idle");
    const idle = setTimeout(() => mark.setAttribute("data-idle", ""), 1200);
    return () => clearTimeout(idle);
  }, [text]);
  return <span ref={edge} className="stream-edge" aria-hidden="true"><i className="stream-caret"/></span>;
}
