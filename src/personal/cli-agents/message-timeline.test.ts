// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { authorizeLocalCache, clearLocalCache, localCacheScope, queueLocalCache } from "../local-content-cache";
import { userItem } from "./fixtures";
import { CliStream, type SocketLike } from "./stream";

const apiMocks = vi.hoisted(() => ({
  fetchItems: vi.fn(async () => ({ items: [], more: false })),
  fetchTranslationEnabled: vi.fn(async () => false),
}));
vi.mock("./api", async (importOriginal) => ({ ...(await importOriginal<typeof import("./api")>()), ...apiMocks }));
vi.mock("../AgentDesktop", () => ({ RichText: ({ value }: { value: string }) => createElement("p", null, value) }));

import {
  extractTimelineTurns,
  MessageTimeline,
  stripTimelineMarkdown,
} from "./MessageTimeline";
import type { Block } from "./transcript";
import { findActiveTurnIndex, TranscriptView } from "./TranscriptView";

const SESSION_KEY: CliSessionKey = "dev-1:codex:sess-timeline";

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("NexAgent MessageTimeline", () => {
  it("extracts only user messages and skips assistant replies, interrupts, and team cards", () => {
    const blocks: Block[] = [
      { kind: "user", id: "u1", item: { id: "u1", kind: "user", text: "这里的 **worktree** 是什么机制创建的？", ts: 1000 } },
      { kind: "assistant", id: "a1", item: { id: "a1", kind: "assistant", text: "红框里有 13 个 Git worktree。", ts: 1200 } },
      { kind: "user", id: "u_int", item: { id: "u_int", kind: "user", text: "[Request interrupted by user]", ts: 1300 } },
      { kind: "user", id: "u2", item: { id: "u2", kind: "user", text: "![截图](/api/cli-agents/images/11111111-1111-1111-1111-111111111111)", ts: 2000 } },
      { kind: "assistant", id: "a3", item: { id: "a3", kind: "assistant", text: "已确认并清理旧记录。", ts: 2100 } },
    ];

    const turns = extractTimelineTurns(blocks);
    expect(turns).toEqual([
      { id: "u1", index: 1, question: "这里的 worktree 是什么机制创建的？", ts: 1000 },
      { id: "u2", index: 2, question: "图片消息", ts: 2000 },
    ]);
  });

  it("hides itself with fewer than 2 turns, previews user-only message on hover, and jumps on click", async () => {
    const onJump = vi.fn();
    const turns = [
      { id: "u1", index: 1, question: "第一个问题", ts: 1000 },
      { id: "u2", index: 2, question: "第二个问题", ts: 2000 },
    ];

    await act(async () => {
      root.render(createElement(MessageTimeline, {
        sessionKey: SESSION_KEY,
        turns: [turns[0]!],
        activeTurnId: "u1",
        onJump,
      }));
    });
    expect(container.querySelector(".na-timeline-rail")).toBeNull();

    await act(async () => {
      root.render(createElement(MessageTimeline, {
        sessionKey: SESSION_KEY,
        turns,
        activeTurnId: "u2",
        onJump,
      }));
    });

    const dots = container.querySelectorAll<HTMLButtonElement>(".na-timeline-dot-btn");
    expect(dots).toHaveLength(2);
    expect(dots[1]?.dataset.active).toBe("1");

    // Hover/focus first dot -> compact preview card shows user message only
    await act(async () => {
      dots[0]!.focus();
    });
    const card = container.querySelector<HTMLButtonElement>(".na-timeline-card");
    expect(card?.textContent).toBe("第一个问题");

    await act(async () => { dots[0]!.click(); });
    expect(onJump).toHaveBeenCalledWith("u1");
  });

  it("strips markdown cleanly in preview helper", () => {
    expect(stripTimelineMarkdown("## 标题\n- 查看 [文档](https://a.test) 和 `code`", 80)).toBe("标题 查看 文档 和 code");
  });

  it("locates the active turn using hint fast-path and binary search without scanning every turn", () => {
    const tops = Array.from({ length: 100 }, (_, i) => i * 200);
    const probe = (threshold: number, hint: number) => {
      let reads = 0;
      const index = findActiveTurnIndex(tops.length, (i) => { reads += 1; return tops[i]!; }, threshold, hint);
      return { index, reads };
    };
    expect(findActiveTurnIndex(0, () => 0, 100)).toBe(-1);
    expect(findActiveTurnIndex(1, () => { throw new Error("should not read"); }, 100)).toBe(0);
    expect(probe(-50, 50).index).toBe(0);
    expect(probe(99_999, 99)).toEqual({ index: 99, reads: 1 });
    expect(probe(10_000, 50)).toEqual({ index: 50, reads: 2 });
    expect(probe(10_250, 50)).toEqual({ index: 51, reads: 3 });
    expect(probe(9_900, 50)).toEqual({ index: 49, reads: 2 });
    // Large jump (e.g. fling or after history prepend shifts indices) completes in O(log N) reads.
    const jumped = probe(16_100, 5);
    expect(jumped.index).toBe(80);
    expect(jumped.reads).toBeLessThanOrEqual(12);
    const prepended = probe(12_000, 2);
    expect(prepended.index).toBe(60);
    expect(prepended.reads).toBeLessThanOrEqual(12);
  });

  it("invalidates cached ordered turn nodes when disk preview turns into annotated live nodes with the same IDs", async () => {
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
    let nextFrameId = 1;
    const frames = new Map<number, FrameRequestCallback>();
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      const id = nextFrameId++;
      frames.set(id, cb);
      return id;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => { frames.delete(id); });
    const flushRaf = async () => {
      await act(async () => {
        const queued = [...frames.values()];
        frames.clear();
        for (const cb of queued) cb(performance.now());
      });
    };
    const rect = (top: number): DOMRect =>
      ({ top, left: 0, right: 300, bottom: top + 40, width: 300, height: 40, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;

    let socket!: SocketLike & { open(): void; push(message: unknown): void };
    const stream = new CliStream({
      url: "ws://localhost/test",
      createSocket: () => {
        socket = {
          binaryType: "blob",
          readyState: 0,
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
          send() {},
          close() {},
          open() { this.readyState = 1; this.onopen?.({}); },
          push(message: unknown) { this.onmessage?.({ data: JSON.stringify(message) }); },
        };
        return socket;
      },
    });

    authorizeLocalCache({ cursor: 1, coreId: "core", bootId: "boot", privacyEpoch: 3 }, "owner");
    const mark1 = "a".repeat(64) + ":u1";
    const mark2 = "b".repeat(64) + ":u2";
    queueLocalCache(localCacheScope(), `cli-tail:${SESSION_KEY}`, {
      items: [userItem("u1", 1000, "第一个问题"), userItem("u2", 2000, "第二个问题")],
      marks: [mark1, mark2],
    });

    try {
      stream.start();
      await act(async () => {
        root.render(createElement(TranscriptView, {
          stream,
          sessionKey: SESSION_KEY,
          engine: "codex",
          onNotes: () => {},
        }));
      });
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
      await flushRaf();

      const scroller = container.querySelector<HTMLElement>("[data-testid=cli-transcript]")!;
      Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
      scroller.getBoundingClientRect = () => rect(0);
      const oldU1 = container.querySelector<HTMLElement>('[data-turn-id="u1"]')!;
      const oldU2 = container.querySelector<HTMLElement>('[data-turn-id="u2"]')!;
      expect(oldU1).toBeTruthy();
      expect(oldU2).toBeTruthy();

      await act(async () => {
        socket.open();
        socket.push({ type: "items", key: SESSION_KEY, reset: true, snapshot: [mark1, mark2], items: [] });
      });

      const newU1 = container.querySelector<HTMLElement>('[data-turn-id="u1"]')!;
      const newU2 = container.querySelector<HTMLElement>('[data-turn-id="u2"]')!;
      expect(newU1).toBeTruthy();
      expect(newU2).toBeTruthy();
      expect(newU1).not.toBe(oldU1);
      expect(newU2).not.toBe(oldU2);

      let detachedReads = 0;
      oldU1.getBoundingClientRect = () => { detachedReads += 1; return rect(0); };
      oldU2.getBoundingClientRect = () => { detachedReads += 1; return rect(0); };
      newU1.getBoundingClientRect = () => rect(20);
      newU2.getBoundingClientRect = () => rect(600);

      await flushRaf();
      const dots = container.querySelectorAll<HTMLButtonElement>(".na-timeline-dot-btn");
      expect(dots).toHaveLength(2);
      expect(dots[0]?.dataset.active).toBe("1");
      expect(detachedReads).toBe(0);

      // Subsequent scroll keeps measuring the replacement nodes rather than the detached preview nodes.
      newU1.getBoundingClientRect = () => rect(-400);
      newU2.getBoundingClientRect = () => rect(40);
      await act(async () => { scroller.dispatchEvent(new Event("scroll")); });
      await flushRaf();
      expect(container.querySelectorAll<HTMLButtonElement>(".na-timeline-dot-btn")[1]?.dataset.active).toBe("1");
      expect(detachedReads).toBe(0);
    } finally {
      stream.stop();
      clearLocalCache();
    }
  });

  it("highlights the latest visible turn while following the tail and jumps without calling scrollIntoView", async () => {
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
    let nextFrameId = 1;
    const frames = new Map<number, FrameRequestCallback>();
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      const id = nextFrameId++;
      frames.set(id, cb);
      return id;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => { frames.delete(id); });
    const flushRaf = async () => {
      await act(async () => {
        const queued = [...frames.values()];
        frames.clear();
        for (const cb of queued) cb(performance.now());
      });
    };
    const rect = (top: number, height = 40): DOMRect =>
      ({ top, left: 0, right: 300, bottom: top + height, width: 300, height, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;

    let socket!: SocketLike & { open(): void; push(message: unknown): void };
    const stream = new CliStream({
      url: "ws://localhost/test",
      createSocket: () => {
        socket = {
          binaryType: "blob",
          readyState: 0,
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
          send() {},
          close() {},
          open() { this.readyState = 1; this.onopen?.({}); },
          push(message: unknown) { this.onmessage?.({ data: JSON.stringify(message) }); },
        };
        return socket;
      },
    });
    const scrollIntoViewSpy = vi.spyOn(Element.prototype, "scrollIntoView");

    try {
      stream.start();
      await act(async () => {
        root.render(createElement(TranscriptView, {
          stream,
          sessionKey: SESSION_KEY,
          engine: "codex",
          onNotes: () => {},
        }));
      });
      await act(async () => {
        socket.open();
        socket.push({
          type: "items",
          key: SESSION_KEY,
          reset: true,
          items: [
            userItem("u1", 1000, "上一个问题"),
            { id: "a1", kind: "assistant", ts: 1200, text: "上一次回复", replyPhase: "final" },
            userItem("u2", 2000, "怎么样了"),
            { id: "a2", kind: "assistant", ts: 2200, text: "最新回复内容", replyPhase: "final" },
          ],
        });
      });

      const scroller = container.querySelector<HTMLElement>("[data-testid=cli-transcript]")!;
      Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 600 });
      Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 1200 });
      scroller.scrollTop = 600;
      scroller.getBoundingClientRect = () => rect(0, 600);
      const scrollToSpy = vi.fn();
      scroller.scrollTo = scrollToSpy as HTMLElement["scrollTo"];

      // Latest user message sits in the lower half of the viewport (below the top 140px threshold)
      // while the transcript is following the bottom: the last dot should still be active.
      const u1 = container.querySelector<HTMLElement>('[data-turn-id="u1"]')!;
      const u2 = container.querySelector<HTMLElement>('[data-turn-id="u2"]')!;
      u1.getBoundingClientRect = () => rect(40);
      u2.getBoundingClientRect = () => rect(340);

      await flushRaf();
      const dots = container.querySelectorAll<HTMLButtonElement>(".na-timeline-dot-btn");
      expect(dots).toHaveLength(2);
      expect(dots[1]?.dataset.active).toBe("1");

      // Clicking the last dot scrolls only the transcript scroller and never calls scrollIntoView.
      await act(async () => { dots[1]!.click(); });
      expect(scrollIntoViewSpy).not.toHaveBeenCalled();
      expect(scrollToSpy).toHaveBeenCalled();

      // Clicking the first dot scrolls only the transcript scroller to its clamped top.
      scrollToSpy.mockClear();
      u1.getBoundingClientRect = () => rect(-200);
      await act(async () => { dots[0]!.click(); });
      expect(scrollIntoViewSpy).not.toHaveBeenCalled();
      expect(scrollToSpy).toHaveBeenCalledWith({ top: 400, behavior: "smooth" });

      // Sending a new message (before any assistant reply arrives) immediately adds and highlights the new last dot.
      await act(async () => {
        root.render(createElement(TranscriptView, {
          stream,
          sessionKey: SESSION_KEY,
          engine: "codex",
          onNotes: () => {},
          pending: [{ id: "m3", text: "刚发出去的消息", at: 3000 }],
          scrollPinNonce: 1,
        }));
      });
      const pendingNode = container.querySelector<HTMLElement>('[data-turn-id="pending:m3"]')!;
      expect(pendingNode).toBeTruthy();
      u1.getBoundingClientRect = () => rect(-300);
      u2.getBoundingClientRect = () => rect(40);
      pendingNode.getBoundingClientRect = () => rect(420);
      await flushRaf();
      const updatedDots = container.querySelectorAll<HTMLButtonElement>(".na-timeline-dot-btn");
      expect(updatedDots).toHaveLength(3);
      expect(updatedDots[2]?.dataset.active).toBe("1");
    } finally {
      scrollIntoViewSpy.mockRestore();
      stream.stop();
    }
  });
});
