import { describe, expect, it } from "vitest";
import { BotLatencyTracker, detectClientPlatform, hasVisibleAssistantBody } from "./bot-latency";

describe("BotLatencyTracker (Web/Windows/Android)", () => {
  it("measures submit -> first visible body character with local monotonic clock once per task", () => {
    let clock = 1_000;
    const tracker = new BotLatencyTracker(() => clock);

    tracker.beginSubmit("c1", "bot-1", "bot-1:main", true);
    tracker.bindTask("c1", "task-1");

    // Empty heartbeats and placeholders must NOT trigger a sample.
    clock = 1_150;
    expect(tracker.observeVisible("task-1", "bot-1:main", "   \n", { role: "assistant", foreground: true }, "web")).toBeUndefined();
    expect(tracker.observeVisible("task-1", "bot-1:main", "思考中...", { role: "assistant", foreground: true }, "web")).toBeUndefined();
    expect(tracker.observeVisible("task-1", "bot-1:main", "draft", { role: "assistant", isPlaceholder: true, foreground: true }, "web")).toBeUndefined();
    expect(tracker.observeVisible("task-1", "bot-1:main", "thought", { role: "assistant", isThinking: true, foreground: true }, "web")).toBeUndefined();
    expect(tracker.observeVisible("task-1", "bot-1:main", "tool", { role: "assistant", isToolOnly: true, foreground: true }, "web")).toBeUndefined();

    // First real visible body character emits exact monotonic delta.
    clock = 1_420;
    const sample = tracker.observeVisible("task-1", "bot-1:main", "你好，这是正文", { role: "assistant", foreground: true }, "windows");
    expect(sample).toEqual({
      botId: "bot-1",
      taskId: "task-1",
      firstVisibleMs: 420,
      platform: "windows",
    });

    // Duplicate observations for the same task must not re-report.
    clock = 1_900;
    expect(tracker.observeVisible("task-1", "bot-1:main", "更多正文", { role: "assistant", foreground: true }, "windows")).toBeUndefined();
  });

  it("never fabricates samples for replays, backgrounded tabs, switched conversations, or errors", () => {
    let clock = 500;
    const tracker = new BotLatencyTracker(() => clock);

    // Background submit is never tracked.
    tracker.beginSubmit("bg", "bot-1", "bot-1:main", false);
    tracker.bindTask("bg", "task-bg");
    expect(tracker.observeVisible("task-bg", "bot-1:main", "正文", { role: "assistant", foreground: true }, "web")).toBeUndefined();

    // Replay disqualifies pending task.
    tracker.beginSubmit("c2", "bot-1", "bot-1:main", true);
    tracker.bindTask("c2", "task-replay");
    clock = 900;
    expect(tracker.observeVisible("task-replay", "bot-1:main", "回放正文", { role: "assistant", isReplay: true, foreground: true }, "web")).toBeUndefined();
    expect(tracker.observeVisible("task-replay", "bot-1:main", "后续正文", { role: "assistant", isReplay: false, foreground: true }, "web")).toBeUndefined();

    // Visibility loss invalidates pending tasks.
    tracker.beginSubmit("c3", "bot-1", "bot-1:main", true);
    tracker.bindTask("c3", "task-hidden");
    tracker.invalidateAll();
    clock = 1_500;
    expect(tracker.observeVisible("task-hidden", "bot-1:main", "切回前台后正文", { role: "assistant", foreground: true }, "android")).toBeUndefined();

    // Error messages never count as valid first visible body text.
    tracker.beginSubmit("c4", "bot-1", "bot-1:main", true);
    tracker.bindTask("c4", "task-err");
    expect(tracker.observeVisible("task-err", "bot-1:main", "执行失败", { role: "assistant", kind: "error", foreground: true }, "web")).toBeUndefined();
  });

  it("detects client platform accurately and filters placeholder text", () => {
    expect(detectClientPlatform("win32")).toBe("windows");
    expect(detectClientPlatform("android")).toBe("android");
    expect(detectClientPlatform(undefined)).toBe("web");
    expect(hasVisibleAssistantBody("...")).toBe(false);
    expect(hasVisibleAssistantBody("正在思考…")).toBe(false);
    expect(hasVisibleAssistantBody("A")).toBe(true);
  });
});
