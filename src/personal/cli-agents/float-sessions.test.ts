import { describe, expect, it } from "vitest";
import type { CliAttentionView, CliRequestView, CliSessionView } from "../../../shared/cli-agents";
import { assistantItem, permissionRequest, questionRequest, session, toolItem, userItem } from "./fixtures";
import { FloatTracker, floatRows, replyPreview, requestPreview } from "./float-sessions";
import { EMPTY_STORE, mergePending } from "./requests";

const rows = (overrides: Partial<CliSessionView>, pending: CliRequestView[] = []) =>
  floatRows([session(overrides)], [], mergePending(EMPTY_STORE, pending), 2000, () => undefined);

describe("floating session directory", () => {
  it("uses workbench titles and filters side, hidden and archived sessions", () => {
    const entries = [session(), session({ nativeId: "hidden", hidden: true }), session({ nativeId: "old", archived: true }),
      session({ nativeId: "side", sideOf: "s1" }), session({ nativeId: "archived" })];
    const meta = { id: "row", cwd: "", kind: "main" as const, title: "改名", archived: false, version: 1 };
    const visible = floatRows(entries, [
      { ...meta, sessionKey: entries[0].key }, { ...meta, id: "other", sessionKey: entries[4].key, archived: true },
    ], EMPTY_STORE, 2000, () => undefined);
    expect(visible.map(row => row.title)).toEqual(["改名"]);
  });

  it("shows a returned dispatch without displacing an active permission request", () => {
    const s = session();
    const result: CliAttentionView = { key: s.key, phase: "failed", since: 1000, rank: 40, counted: false };
    const attention = { byKey: new Map([[s.key, result]]), needsYou: 0, unread: 0 };
    const label = (pending: CliRequestView[]) =>
      floatRows([s], [], mergePending(EMPTY_STORE, pending), 2000, () => undefined, attention)[0].label;
    expect(label([])).toBe("失败");
    expect(label([permissionRequest()])).toBe("等你批准");
  });

  it("does not announce an initial directory or replayed cards, including split snapshots", () => {
    const tracker = new FloatTracker(1500);
    expect(tracker.observe(rows({ state: "running" }))).toEqual([]);
    expect(tracker.observe(rows({}, [permissionRequest()]))).toEqual([]);
    const card = questionRequest({ createdAt: 1600 });
    expect(tracker.observe(rows({}, [card]))).toEqual([{ kind: "waiting", key: card.key, text: "用哪个框架？" }]);
    expect(tracker.observe(rows({}))).toEqual([]);
    expect(tracker.observe(rows({}, [card]))).toEqual([]);
  });

  it("ignores running progress but detects a finish and a short turn between snapshots", () => {
    const tracker = new FloatTracker(1000);
    tracker.observe(rows({}));
    expect(tracker.observe(rows({ state: "running", lastActivityAt: 1100 }))).toEqual([]);
    expect(tracker.observe(rows({ state: "running", lastActivityAt: 1200 }))).toEqual([]);
    expect(tracker.observe(rows({ lastActivityAt: 1300 }))).toMatchObject([{ kind: "ended", since: 1000 }]);
    expect(tracker.observe(rows({ lastActivityAt: 1300 }))).toEqual([]);
    expect(tracker.observe(rows({ lastActivityAt: 1500 }))).toMatchObject([{ kind: "check", since: 1300 }]);
  });

  it("uses Core attention for results instead of announcing idle, handled or already seen turns", () => {
    const tracker = new FloatTracker(1000);
    const observe = (at: number, phase?: CliAttentionView["phase"]) => {
      const s = session({ state: phase === "working" ? "running" : "idle", lastActivityAt: at });
      const view = phase && { key: s.key, phase, since: 1200, rank: 20, counted: phase === "error" };
      return tracker.observe(floatRows([s], [], EMPTY_STORE, 2000, () => undefined, {
        byKey: view ? new Map([[s.key, view]]) : new Map(), needsYou: view?.counted ? 1 : 0, unread: phase === "done" ? 1 : 0,
      }));
    };
    expect(observe(1000, "working")).toEqual([]);
    expect(observe(1200)).toEqual([]);
    expect(observe(1300, "completed")).toEqual([]);
    expect(observe(1400, "idle")).toEqual([]);
    expect(observe(1400, "done")).toMatchObject([{ kind: "ended" }]);
    expect(observe(1500, "done")).toEqual([]);
    expect(observe(1500)).toEqual([]);
    expect(observe(1600, "error")).toMatchObject([{ kind: "waiting", text: "出错" }]);
    expect(observe(1700, "error")).toEqual([]);
  });

  it("omits sensitive values, commands, commentary and previous turns from passive previews", () => {
    expect(requestPreview(permissionRequest({ kind: "secret-reveal", summary: "private" }))).not.toContain("private");
    expect(requestPreview(permissionRequest({ summary: "command args" }))).not.toContain("command args");
    const items = [assistantItem("old", 10), userItem("new", 11), toolItem("work", 12),
      { kind: "assistant" as const, id: "note", ts: 13, text: "commentary", replyPhase: "commentary" as const }];
    expect(replyPreview(items, 0)).toBeUndefined();
    expect(replyPreview([...items, assistantItem("reply", 15, "完成\n修改")], 11)).toEqual({ id: "reply", text: "完成 修改" });
    expect(replyPreview([assistantItem("stale", 10)], 10)).toBeUndefined();
  });
});
