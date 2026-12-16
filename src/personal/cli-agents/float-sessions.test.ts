import { describe, expect, it } from "vitest";
import type { CliRequestView, CliSessionView } from "../../../shared/cli-agents";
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
