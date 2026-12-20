// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from "vitest";
import { readSessionView, saveSessionView } from "./session-view";
import { terminalLabels } from "./terminal-i18n";
import { claimScrollHint, readTermMode, saveTermMode } from "./terminal-logic";

describe("session view preferences", () => {
  beforeEach(() => localStorage.clear());

  it("defaults to chat and retains the 200 most recently chosen views", () => {
    expect(readSessionView("dev:claude:0")).toBe("chat");
    for (let i = 0; i < 200; i++) saveSessionView(`dev:claude:${i}`, "terminal");
    saveSessionView("dev:claude:0", "terminal");
    saveSessionView("dev:codex:0", "terminal");
    expect(JSON.parse(localStorage.getItem("nexbot.cli.sessionViews")!)).toHaveLength(200);
    expect(readSessionView("dev:claude:0")).toBe("terminal");
    expect(readSessionView("dev:claude:1")).toBe("chat");
    expect(readSessionView("dev:claude:2")).toBe("terminal");
    expect(readSessionView("dev:codex:0")).toBe("terminal");
    saveSessionView("dev:codex:0", "chat");
    expect(readSessionView("dev:codex:0")).toBe("chat");
  });

  it("remembers the explicitly chosen terminal mode across sessions", () => {
    expect(readTermMode()).toBe("control");
    saveTermMode("observe");
    expect(localStorage.getItem("nexbot.cli.termMode")).toBe("observe");
    expect(readTermMode()).toBe("observe");
    saveTermMode("control");
    expect(readTermMode()).toBe("control");
  });

  it("recovers from malformed preferences and claims the scroll hint once", () => {
    localStorage.setItem("nexbot.cli.sessionViews", "broken");
    localStorage.setItem("nexbot.cli.termMode", "other");
    expect(readSessionView("dev:claude:0")).toBe("chat");
    expect(readTermMode()).toBe("control");
    expect(claimScrollHint()).toBe(true);
    expect(claimScrollHint()).toBe(false);
  });

  it("provides both page languages with the elapsed wait", () => {
    expect(terminalLabels("zh-CN").waiting(4)).toBe("电脑还没响应 · 已等 4 秒");
    expect(terminalLabels("en-US").waiting(5)).toContain("5s");
    expect(terminalLabels("en").terminal).toBe("Terminal");
  });
});
