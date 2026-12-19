// @vitest-environment happy-dom
import { act, createElement, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTranscriptScroll, type TranscriptScrollController } from "../lib/bottom-follow";

interface BoxState {
  clientHeight: number;
  scrollHeight: number;
  scrollTop: number;
}

describe("useTranscriptScroll deferred follow catch-up", () => {
  let root: Root;
  let container: HTMLDivElement;
  let resizeCallbacks: Set<ResizeObserverCallback>;
  let controller!: TranscriptScrollController;
  let onFollowingChange: ReturnType<typeof vi.fn<(following: boolean) => void>>;

  function Harness({ observeKey }: { observeKey: string | null }) {
    const scrollRef = useRef<HTMLDivElement>(null);
    const contentRef = useRef<HTMLDivElement>(null);
    controller = useTranscriptScroll({ scrollRef, contentRef, observeKey, onFollowingChange });
    return createElement(
      "div",
      { ref: scrollRef, "data-testid": "scroller" },
      createElement("div", { ref: contentRef, "data-testid": "content" }),
    );
  }

  function triggerResize() {
    for (const cb of resizeCallbacks) {
      cb([], {} as ResizeObserver);
    }
  }

  async function mount(observeKey: string | null = "s1") {
    await act(async () => {
      root.render(createElement(Harness, { observeKey }));
    });
    const scroller = container.querySelector<HTMLDivElement>("[data-testid=scroller]")!;
    const box: BoxState = { clientHeight: 500, scrollHeight: 1000, scrollTop: 500 };
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => box.clientHeight });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => box.scrollHeight });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => box.scrollTop,
      set: (value: number) => { box.scrollTop = value; },
    });
    await act(async () => { controller.pinToBottom("auto"); });
    return { scroller, box };
  }

  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    resizeCallbacks = new Set();
    vi.stubGlobal("ResizeObserver", class {
      private readonly cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) { this.cb = cb; }
      observe() { resizeCallbacks.add(this.cb); }
      unobserve() {}
      disconnect() { resizeCallbacks.delete(this.cb); }
    });
    onFollowingChange = vi.fn();
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it("coalesces one deferred catch-up when content grows during a brief upward-intent window at the bottom", async () => {
    const { scroller, box } = await mount("s1");
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));

    vi.advanceTimersByTime(50);
    box.scrollHeight = 1150;
    triggerResize();
    controller.applyLayout();
    vi.advanceTimersByTime(50);
    box.scrollHeight = 1200;
    triggerResize();

    expect(box.scrollTop).toBe(500);
    expect(controller.followingRef.current).toBe(true);
    expect(vi.getTimerCount()).toBe(1);

    // Still suppressed inside the 260ms window, then catches up once after expiry.
    vi.advanceTimersByTime(150);
    expect(box.scrollTop).toBe(500);
    vi.advanceTimersByTime(20);
    expect(box.scrollTop).toBe(700);
    expect(controller.followingRef.current).toBe(true);
  });

  it("does not snap back when the user actually scrolls up or keeps gesturing upward", async () => {
    const { scroller, box } = await mount("s1");
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));
    vi.advanceTimersByTime(50);
    box.scrollHeight = 1200;
    triggerResize();

    // Another upward gesture extends the window rather than snapping early.
    vi.advanceTimersByTime(150);
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));
    vi.advanceTimersByTime(100);
    expect(box.scrollTop).toBe(500);
    expect(vi.getTimerCount()).toBe(1);

    // Actual upward scroll detaches and cancels the pending correction.
    box.scrollTop = 460;
    await act(async () => { controller.onScroll(); });
    expect(controller.followingRef.current).toBe(false);
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(400);
    expect(box.scrollTop).toBe(460);

    // Even if scrollTop moved up before an onScroll event arrived, expiry detaches instead of yanking.
    box.scrollTop = 700;
    await act(async () => { controller.pinToBottom("auto"); });
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));
    box.scrollHeight = 1400;
    triggerResize();
    box.scrollTop = 640;
    vi.advanceTimersByTime(300);
    expect(box.scrollTop).toBe(640);
    expect(controller.followingRef.current).toBe(false);
  });

  it("cancels deferred catch-up on prepend anchor, session switch, reset, and unmount", async () => {
    const { scroller, box } = await mount("s1");
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));
    box.scrollHeight = 1200;
    triggerResize();
    controller.capturePrependAnchor();
    vi.advanceTimersByTime(300);
    expect(box.scrollTop).toBe(500);

    box.scrollTop = 700;
    await act(async () => { controller.pinToBottom("auto"); });
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));
    box.scrollHeight = 1400;
    triggerResize();
    await act(async () => { root.render(createElement(Harness, { observeKey: "s2" })); });
    vi.advanceTimersByTime(300);
    expect(box.scrollTop).toBe(700);

    box.scrollTop = 900;
    await act(async () => { controller.pinToBottom("auto"); });
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));
    box.scrollHeight = 1600;
    triggerResize();
    await act(async () => { controller.reset(true); });
    vi.advanceTimersByTime(300);
    expect(box.scrollTop).toBe(900);

    box.scrollTop = 1100;
    await act(async () => { controller.pinToBottom("auto"); });
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -4 }));
    box.scrollHeight = 1800;
    triggerResize();
    await act(async () => { root.unmount(); });
    vi.advanceTimersByTime(300);
    expect(box.scrollTop).toBe(1100);
  });
});
