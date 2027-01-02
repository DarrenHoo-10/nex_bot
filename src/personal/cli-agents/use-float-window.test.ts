// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import type { FloatBridge, FloatEvent } from "./float-bridge";
import { useFloatWindow } from "./use-float-window";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  delete document.documentElement.dataset.dark;
});

it("keeps the orb anchored, delays hover, bridges the gap and cancels on leave", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  let receive!: (event: FloatEvent) => void;
  const unsubscribe = vi.fn();
  const bridge: FloatBridge = {
    listen(callback) { receive = callback; return unsubscribe; },
    layout: vi.fn(), start: vi.fn(), move: vi.fn(), end: vi.fn(), main: vi.fn(), expired: vi.fn(),
  };
  let controls!: ReturnType<typeof useFloatWindow>;
  function Dock() {
    controls = useFloatWindow(bridge, "compact", false, 222, () => {});
    return null;
  }
  const root = createRoot(document.createElement("div"));
  try {
    await act(async () => root.render(createElement(Dock)));
    act(() => receive({ type: "init", preferences: { enabled: true, usage: true, snap: true, period: "week", scope: "local", account: "" }, toggle: true, voice: true, dark: false }));
    expect(controls.mode).toBe("orb");
    act(() => { controls.dock.onPointerEnter(); vi.advanceTimersByTime(319); });
    expect(controls.expanded).toBe(false);
    act(() => { controls.dock.onPointerLeave(); vi.advanceTimersByTime(500); });
    expect(controls.expanded).toBe(false);
    act(() => { controls.dock.onPointerEnter(); vi.advanceTimersByTime(320); });
    expect(controls.expanded).toBe(true);
    expect(bridge.layout).toHaveBeenLastCalledWith(expect.objectContaining({ mode: "orb", cardHeight: 222 }));
    act(() => { controls.dock.onPointerLeave(); vi.advanceTimersByTime(149); });
    expect(controls.expanded).toBe(true);
    act(() => { controls.dock.onPointerEnter(); vi.advanceTimersByTime(500); });
    expect(controls.expanded).toBe(true);
    act(() => { controls.dock.onPointerLeave(); vi.advanceTimersByTime(150); });
    expect(controls.expanded).toBe(false);
    expect(bridge.layout).toHaveBeenLastCalledWith(expect.objectContaining({ mode: "orb", cardHeight: 0 }));
  } finally {
    act(() => root.unmount());
  }
  expect(unsubscribe).toHaveBeenCalledOnce();
});
