// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";
import {
  extractTimelineTurns,
  MessageTimeline,
  stripTimelineMarkdown,
} from "./MessageTimeline";
import type { Block } from "./transcript";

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
      dots[0]!.dispatchEvent(new FocusEvent("focus", { bubbles: true }));
    });
    const card = container.querySelector<HTMLButtonElement>(".na-timeline-card");
    expect(card?.textContent).toBe("第一个问题");

    await act(async () => { dots[0]!.click(); });
    expect(onJump).toHaveBeenCalledWith("u1");
  });

  it("strips markdown cleanly in preview helper", () => {
    expect(stripTimelineMarkdown("## 标题\n- 查看 [文档](https://a.test) 和 `code`", 80)).toBe("标题 查看 文档 和 code");
  });
});
