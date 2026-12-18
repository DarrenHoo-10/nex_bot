import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent, type PointerEvent } from "react";
import type { FloatBridge, FloatEdge, FloatEvent, FloatLayout, FloatMode } from "./float-bridge";

export function useFloatWindow(bridge: FloatBridge, panel: "compact" | "list" | "chat", peek: boolean, barWidth: number,
  command: (event: FloatEvent) => void, hasAlert = false) {
  const [ready, setReady] = useState(false);
  const [dark, setDark] = useState(false);
  const [permanent, setPermanent] = useState(false);
  const [hover, setHover] = useState(false);
  const [pointerInside, setPointerInside] = useState(false);
  const [tucked, setTucked] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const [wide, setWide] = useState(false);
  const [layout, setLayout] = useState<FloatLayout>();
  const timer = useRef<number | undefined>(undefined);
  const tuckTimer = useRef<number | undefined>(undefined);
  const wasTuckedOnDown = useRef(false);
  const dragging = useRef<{ id: number; x: number; y: number } | null>(null);
  const moved = useRef(false);
  const latest = useRef(command);
  latest.current = command;
  const mode: FloatMode = panel === "compact" ? (permanent || hover ? "bar" : "orb") : panel;
  const preview = panel === "compact" && peek;
  const canTuck = mode === "orb" && Boolean(layout?.edge) && !permanent && !preview && !hasAlert && !pointerInside && !isDragging;
  const cancelHover = () => window.clearTimeout(timer.current);
  const cancelTuck = () => window.clearTimeout(tuckTimer.current);
  useEffect(() => {
    const release = bridge.listen(event => {
      if (event.type === "layout") { setLayout(event); return; }
      if (event.type === "init" || event.type === "theme") setDark(event.dark);
      if (event.type === "init" || event.type === "dock") {
        cancelHover();
        setHover(false);
        setPermanent(event.permanent);
      }
      if (event.type === "init") setReady(true);
      latest.current(event);
    });
    return () => { release(); cancelHover(); cancelTuck(); };
  }, [bridge]);
  useEffect(() => {
    cancelTuck();
    if (!canTuck) {
      setTucked(false);
      return;
    }
    tuckTimer.current = window.setTimeout(() => setTucked(true), 850);
    return cancelTuck;
  }, [canTuck]);
  const stripWidth = mode === "bar" ? barWidth : 0;
  useLayoutEffect(() => {
    if (panel !== "compact") { cancelHover(); setHover(false); setPointerInside(false); }
    if (ready) bridge.layout({ mode, preview, wide, barWidth: stripWidth, tucked });
  }, [bridge, panel, ready, mode, preview, wide, stripWidth, tucked]);
  useLayoutEffect(() => { document.documentElement.dataset.dark = dark ? "1" : "0"; }, [dark]);

  function reveal() {
    cancelTuck();
    setTucked(false);
  }
  function enter() {
    cancelHover();
    cancelTuck();
    setPointerInside(true);
    setTucked(false);
    if (dragging.current || permanent || hover) return;
    timer.current = window.setTimeout(() => setHover(true), 320);
  }
  function leave() {
    cancelHover();
    setPointerInside(false);
    if (dragging.current || permanent) return;
    // Ignore a synthetic leave while Windows repositions the outer HWND under the cursor.
    timer.current = window.setTimeout(() => {
      if (!document.querySelector(".float-dock:hover")) setHover(false);
    }, 120);
  }
  function start(event: PointerEvent<HTMLElement>) {
    if (event.button !== 0 || !event.isPrimary) return;
    moved.current = false;
    const target = (event.target as Element).closest<HTMLElement>("[data-float-drag]");
    if (!target || (event.target as Element).closest("[data-float-control]")) return;
    cancelHover();
    cancelTuck();
    wasTuckedOnDown.current = tucked;
    setTucked(false);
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
    if (moved.current && hover) leave();
  }
  function suppressDragClick(event: MouseEvent<HTMLElement>) {
    if (event.detail && (moved.current || wasTuckedOnDown.current)) { event.preventDefault(); event.stopPropagation(); }
    moved.current = false;
    wasTuckedOnDown.current = false;
  }
  function context(event: MouseEvent<HTMLElement>) {
    event.preventDefault();
    cancelHover();
    cancelTuck();
    setTucked(false);
    bridge.menu();
  }
  return {
    mode, dark, wide, tucked, isDragging, layout, reveal, enlarge: () => setWide(value => !value),
    dock: { onPointerEnter: enter, onPointerLeave: leave, onContextMenu: context },
    drag: { onPointerDown: start, onPointerMove: move, onPointerUp: end, onPointerCancel: end, onLostPointerCapture: end, onClickCapture: suppressDragClick },
  };
}
