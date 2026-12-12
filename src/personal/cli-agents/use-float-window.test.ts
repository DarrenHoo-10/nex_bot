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

it("waits 300 ms, cancels a brief hover and respects the native permanent-strip menu", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  let receive!: (event: FloatEvent) => void;
  const unsubscribe = vi.fn();
  const bridge: FloatBridge = {
    listen(callback) { receive = callback; return unsubscribe; },
    layout: vi.fn(), start: vi.fn(), move: vi.fn(), end: vi.fn(), menu: vi.fn(), main: vi.fn(), expired: vi.fn(),
  };
  let controls!: ReturnType<typeof useFloatWindow>;
  function Dock() {
    controls = useFloatWindow(bridge, "compact", false, 222, () => {});
    return null;
  }
  const root = createRoot(document.createElement("div"));
  try {
    await act(async () => root.render(createElement(Dock)));
    act(() => receive({ type: "init", permanent: false, toggle: true, voice: true, dark: false }));
    expect(controls.mode).toBe("orb");
    act(() => { controls.dock.onPointerEnter(); vi.advanceTimersByTime(299); });
    expect(controls.mode).toBe("orb");
    act(() => { controls.dock.onPointerLeave(); vi.advanceTimersByTime(500); });
    expect(controls.mode).toBe("orb");
    act(() => { controls.dock.onPointerEnter(); vi.advanceTimersByTime(300); });
    expect(controls.mode).toBe("bar");
    expect(bridge.layout).toHaveBeenLastCalledWith(expect.objectContaining({ mode: "bar", barWidth: 222 }));
    act(() => { controls.dock.onPointerLeave(); vi.advanceTimersByTime(100); });
    expect(controls.mode).toBe("orb");
    act(() => receive({ type: "dock", permanent: true }));
    act(() => { controls.dock.onPointerLeave(); vi.advanceTimersByTime(500); });
    expect(controls.mode).toBe("bar");
    act(() => receive({ type: "dock", permanent: false }));
    expect(controls.mode).toBe("orb");
  } finally {
    act(() => root.unmount());
  }
  expect(unsubscribe).toHaveBeenCalledOnce();
});
