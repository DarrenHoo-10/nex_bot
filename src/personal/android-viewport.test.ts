import { expect, it, vi } from "vitest";
import { installViewportHeight } from "./android-viewport";

function fakeHost(innerHeight: number, visual?: number) {
  const listeners = new Map<string, () => void>(), visualListeners = new Map<string, () => void>();
  const host = {
    innerHeight, addEventListener: (type: string, fn: () => void) => { listeners.set(type, fn); },
    visualViewport: visual === undefined ? null : { height: visual, addEventListener: (type: string, fn: () => void) => { visualListeners.set(type, fn); } },
  };
  return { host, listeners, visualListeners };
}
const rootStyle = () => { const values = new Map<string, string>(); return { style: { setProperty: (name: string, value: string) => { values.set(name, value); } } as unknown as CSSStyleDeclaration, values }; };

it("publishes one percent of the height and follows resizes", () => {
  const { host, listeners } = fakeHost(800), root = rootStyle();
  installViewportHeight(host as never, root);
  expect(root.values.get("--nex-vh")).toBe("8px");
  host.innerHeight = 500; listeners.get("resize")!();
  expect(root.values.get("--nex-vh")).toBe("5px");
});
it("prefers the visual viewport, which shrinks with the keyboard", () => {
  const { host, visualListeners } = fakeHost(800, 480), root = rootStyle();
  installViewportHeight(host as never, root);
  expect(root.values.get("--nex-vh")).toBe("4.8px");
  (host.visualViewport as { height: number }).height = 760; visualListeners.get("resize")!();
  expect(root.values.get("--nex-vh")).toBe("7.6px");
});
it("never publishes a zero height, which would collapse the layout again", () => {
  const { host } = fakeHost(0), root = rootStyle(), set = vi.spyOn(root.style, "setProperty");
  installViewportHeight(host as never, root);
  expect(set).not.toHaveBeenCalled();
});
it("skips redundant writes when the effective viewport height is unchanged", () => {
  const { host, listeners, visualListeners } = fakeHost(800, 500), root = rootStyle(), set = vi.spyOn(root.style, "setProperty");
  installViewportHeight(host as never, root);
  expect(set).toHaveBeenCalledTimes(1);
  listeners.get("resize")!();
  visualListeners.get("resize")!();
  listeners.get("load")!();
  expect(set).toHaveBeenCalledTimes(1);
});

it("coalesces burst resize events into one frame write and ignores bounce-backs and subpixel jitter", () => {
  const { host, listeners, visualListeners } = fakeHost(800, 800);
  const root = rootStyle();
  const set = vi.spyOn(root.style, "setProperty");
  let nextId = 1;
  const frames = new Map<number, FrameRequestCallback>();
  const rafHost = {
    ...host,
    requestAnimationFrame: (cb: FrameRequestCallback) => {
      const id = nextId++;
      frames.set(id, cb);
      return id;
    },
    cancelAnimationFrame: (id: number) => {
      frames.delete(id);
    },
  };
  const flushFrames = () => {
    const queued = [...frames.values()];
    frames.clear();
    for (const cb of queued) cb(16);
  };
  const dispose = installViewportHeight(rafHost as never, root);
  expect(set).toHaveBeenCalledTimes(1);
  expect(root.values.get("--nex-vh")).toBe("8px");

  // Multiple changes inside one frame collapse to a single final write.
  (host.visualViewport as { height: number }).height = 620;
  listeners.get("resize")!();
  (host.visualViewport as { height: number }).height = 480;
  visualListeners.get("resize")!();
  expect(frames.size).toBe(1);
  expect(set).toHaveBeenCalledTimes(1);
  flushFrames();
  expect(set).toHaveBeenCalledTimes(2);
  expect(root.values.get("--nex-vh")).toBe("4.8px");

  // Subpixel DPR wobble (< 0.5px) is skipped without queuing a write.
  (host.visualViewport as { height: number }).height = 480.36;
  visualListeners.get("resize")!();
  expect(frames.size).toBe(0);
  expect(set).toHaveBeenCalledTimes(2);

  // A transient bounce back to the previous height within the same frame produces no write.
  (host.visualViewport as { height: number }).height = 600;
  visualListeners.get("resize")!();
  (host.visualViewport as { height: number }).height = 480;
  visualListeners.get("resize")!();
  flushFrames();
  expect(set).toHaveBeenCalledTimes(2);

  // Cleanup cancels a pending frame.
  (host.visualViewport as { height: number }).height = 700;
  visualListeners.get("resize")!();
  expect(frames.size).toBe(1);
  dispose();
  expect(frames.size).toBe(0);
});

it("publishes the first non-zero height immediately after starting at zero", () => {
  const { host, listeners } = fakeHost(0);
  const root = rootStyle();
  const raf = vi.fn(() => 1);
  installViewportHeight({ ...host, requestAnimationFrame: raf } as never, root);
  expect(root.values.has("--nex-vh")).toBe(false);
  host.innerHeight = 720;
  listeners.get("resize")!();
  expect(root.values.get("--nex-vh")).toBe("7.2px");
  expect(raf).not.toHaveBeenCalled();
});
