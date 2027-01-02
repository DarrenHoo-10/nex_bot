import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent, type PointerEvent } from "react";
import type { FloatBridge, FloatEdge, FloatEvent, FloatLayout, FloatMode } from "./float-bridge";

export function useFloatWindow(bridge: FloatBridge, panel: "compact" | "list" | "chat", peek: boolean, cardHeight: number,
  command: (event: FloatEvent) => void) {
  const [ready, setReady] = useState(false);
  const [dark, setDark] = useState(false);
  const [hover, setHover] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const [wide, setWide] = useState(false);
  const [layout, setLayout] = useState<FloatLayout>();
  const timer = useRef<number | undefined>(undefined);
  const dragging = useRef<{ id: number; x: number; y: number } | null>(null);
  const moved = useRef(false);
  const latest = useRef(command);
  latest.current = command;
  const mode: FloatMode = panel === "compact" ? "orb" : panel;
  const expanded = mode === "orb" && hover && !isDragging;
  const preview = mode === "orb" && peek && !expanded && !isDragging;
  const height = expanded ? cardHeight : 0;
  const cancelHover = () => window.clearTimeout(timer.current);
  useEffect(() => {
    const release = bridge.listen(event => {
      if (event.type === "layout") { setLayout(event); return; }
      if (event.type === "init" || event.type === "theme") setDark(event.dark);
      if (event.type === "init") setReady(true);
      latest.current(event);
    });
    return () => { release(); cancelHover(); };
  }, [bridge]);
  useLayoutEffect(() => {
    if (panel !== "compact") { cancelHover(); setHover(false); }
    if (ready) bridge.layout({ mode, preview, wide, cardHeight: height });
  }, [bridge, panel, ready, mode, preview, wide, height]);
  useLayoutEffect(() => { document.documentElement.dataset.dark = dark ? "1" : "0"; }, [dark]);

  function enter() {
    cancelHover();
    if (dragging.current || hover) return;
    timer.current = window.setTimeout(() => setHover(true), 320);
  }
  function leave() {
    cancelHover();
    if (dragging.current) return;
    // Ignore a synthetic leave while the native window is resized under the pointer.
    timer.current = window.setTimeout(() => {
      if (!document.querySelector(".float-dock:hover, .float-hover:hover")) setHover(false);
    }, 150);
  }
  function start(event: PointerEvent<HTMLElement>) {
    if (event.button !== 0 || !event.isPrimary) return;
    moved.current = false;
    const target = (event.target as Element).closest<HTMLElement>("[data-float-drag]");
    if (!target || (event.target as Element).closest("[data-float-control]")) return;
    cancelHover();
    target.setPointerCapture(event.pointerId);
    dragging.current = { id: event.pointerId, x: event.screenX, y: event.screenY };
    bridge.start((target.dataset.floatDrag || undefined) as FloatEdge | undefined);
  }
  function move(event: PointerEvent<HTMLElement>) {
    const start = dragging.current;
    if (!start || event.pointerId !== start.id) return;
    if (!moved.current && Math.hypot(event.screenX - start.x, event.screenY - start.y) < 4) return;
    if (!moved.current) setIsDragging(true);
    moved.current = true;
    bridge.move();
  }
  function end(event: PointerEvent<HTMLElement>) {
    if (event.pointerId !== dragging.current?.id) return;
    dragging.current = null;
    setIsDragging(false);
    bridge.end();
    if (moved.current) setHover(false);
  }
  function suppressDragClick(event: MouseEvent<HTMLElement>) {
    if (event.detail && moved.current) { event.preventDefault(); event.stopPropagation(); }
    moved.current = false;
  }
  return {
    mode, dark, wide, isDragging, layout, expanded, enlarge: () => setWide(value => !value),
    dock: { onPointerEnter: enter, onPointerLeave: leave, onContextMenu: (event: MouseEvent) => event.preventDefault() },
    drag: { onPointerDown: start, onPointerMove: move, onPointerUp: end, onPointerCancel: end, onLostPointerCapture: end, onClickCapture: suppressDragClick },
  };
}
