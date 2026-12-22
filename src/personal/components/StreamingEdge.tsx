import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { prefersReducedMotion } from "../ui/motion";

/** Plays a streamed reply out at a reading pace (after beautifului.dev's Streaming Text). Model
 * deltas often land in bursts; the text shown advances at least ~40 characters a second and drains
 * any backlog within about 0.4s, so bursts read as a steady flow without falling behind. */
export function useStreamReveal(target: string, active = true, initialLength = 0): string {
  const seeded = Math.max(0, Math.min(target.length, initialLength));
  const [length, setLength] = useState(() => (active ? seeded : target.length));
  const latestTarget = useRef(target);
  latestTarget.current = target;
  const latestInitial = useRef(initialLength);
  latestInitial.current = initialLength;
  const activeRef = useRef(active);
  activeRef.current = active;
  const prevActiveRef = useRef(active);
  const frameRef = useRef<number | null>(null);
  const previousRef = useRef(0);
  const paintRef = useRef(-Infinity);
  // Without frames to pace by (or with reduced motion) the text shows as it arrives.
  const paced = typeof requestAnimationFrame === "function" && !prefersReducedMotion();

  let effectiveLength = length;
  if (target.length < effectiveLength) effectiveLength = target.length;
  if (seeded > effectiveLength) effectiveLength = seeded;
  if (!prevActiveRef.current && active) effectiveLength = target.length;
  const lengthRef = useRef(effectiveLength);
  lengthRef.current = effectiveLength;

  const cancel = useCallback(() => {
    if (frameRef.current !== null) {
      cancelAnimationFrame(frameRef.current);
      frameRef.current = null;
    }
  }, []);

  const tick = useCallback((now: number) => {
    frameRef.current = null;
    if (!activeRef.current) return;
    const elapsed = Math.min(64, Math.max(0, now - previousRef.current));
    previousRef.current = now;
    const goal = latestTarget.current.length;
    const current = lengthRef.current;
    if (current > goal) {
      lengthRef.current = goal;
      setLength(goal);
      return;
    }
    if (current >= goal) return;
    // About 30 updates a second is smooth enough and halves the Markdown work.
    if (now - paintRef.current >= 32) {
      paintRef.current = now;
      const backlog = goal - current;
      const step = Math.max(1, Math.round(Math.max(40, backlog / 0.4) * Math.max(elapsed, 32) / 1000));
      const next = Math.min(goal, current + step);
      lengthRef.current = next;
      setLength(next);
      if (next >= goal) return;
    }
    frameRef.current = requestAnimationFrame(tick);
  }, []);

  useLayoutEffect(() => {
    const wasActive = prevActiveRef.current;
    prevActiveRef.current = active;
    const goal = latestTarget.current.length;
    if (!wasActive && active) {
      lengthRef.current = goal;
      setLength((current) => (current === goal ? current : goal));
      return;
    }
    const floor = Math.max(0, Math.min(goal, latestInitial.current));
    if (floor > 0) {
      if (floor > lengthRef.current) lengthRef.current = floor;
      setLength((current) => (current < floor ? floor : current));
    }
  }, [active, seeded]);

  useEffect(() => {
    if (!paced || !active) {
      cancel();
      return;
    }
    const goal = latestTarget.current.length;
    if (length > goal) {
      lengthRef.current = goal;
      setLength(goal);
      if (frameRef.current !== null) cancel();
      return;
    }
    if (goal > lengthRef.current && frameRef.current === null) {
      previousRef.current = performance.now();
      paintRef.current = -Infinity;
      frameRef.current = requestAnimationFrame(tick);
    }
  }, [paced, active, target.length, length, cancel, tick]);

  useEffect(() => cancel, [cancel]);

  if (!paced || effectiveLength >= target.length) return target;
  // Never cut a surrogate pair in half.
  const end = /[\uDC00-\uDFFF]/.test(target[effectiveLength] ?? "") ? effectiveLength + 1 : effectiveLength;
  return target.slice(0, end);
}

export function streamingTail(bubble: Element, mark: Element, cached?: Text): Text | undefined {
  const intact = bubble.lastChild === mark && (!cached || bubble.contains(cached));
  if (intact && cached && !mark.contains(cached) && /\S/.test(cached.data)) {
    // An append can leave the old tail connected but no longer last.
    let node: Node = cached;
    while (node !== bubble && (!node.nextSibling || node.nextSibling === mark)) node = node.parentNode!;
    if (node === bubble) return cached;
  }
  // Walk backwards through trailing whitespace, images and empty Markdown blocks.
  const walker = document.createTreeWalker(bubble, NodeFilter.SHOW_TEXT);
  if (intact) {
    walker.currentNode = mark;
    for (let node = walker.previousNode(); node; node = walker.previousNode()) {
      if (/\S/.test(node.nodeValue ?? "")) return node as Text;
    }
    return;
  }
  // Markdown may have replaced the cached block or moved the overlay.
  let last: Text | undefined;
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!mark.contains(node) && /\S/.test(node.nodeValue ?? "")) last = node as Text;
  }
  return last;
}

/** A steady caret after the newest word (plan §3). It is an overlay measured from the rendered text
 * after each update, so the Markdown React renders is never split or touched. Place it last inside
 * the bubble. When the text stops arriving it blinks twice and goes. */
export function StreamingEdge({ text, active = true }: { text: string; active?: boolean }) {
  const edge = useRef<HTMLSpanElement>(null);
  const tail = useRef<Text | undefined>(undefined);
  const frame = useRef<number | null>(null);
  const idle = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const cancel = useCallback(() => {
    if (frame.current !== null) cancelAnimationFrame(frame.current);
    frame.current = null;
    clearTimeout(idle.current);
  }, []);
  useLayoutEffect(() => cancel, [cancel]);
  useLayoutEffect(() => {
    const mark = edge.current, bubble = mark?.parentElement;
    if (!mark || !bubble) return;
    const hide = () => {
      mark.removeAttribute("data-on");
      mark.removeAttribute("data-idle");
    };
    if (!active) { cancel(); tail.current = undefined; hide(); return; }
    if (frame.current !== null) return;
    clearTimeout(idle.current);
    const measure = () => {
      frame.current = null;
      const last = tail.current = streamingTail(bubble, mark, tail.current);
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
      idle.current = setTimeout(() => mark.setAttribute("data-idle", ""), 1200);
    };
    if (typeof requestAnimationFrame === "function") frame.current = requestAnimationFrame(measure);
    else measure();
  }, [text, active, cancel]);
  return <span ref={edge} className="stream-edge" aria-hidden="true"><i className="stream-caret"/></span>;
}
