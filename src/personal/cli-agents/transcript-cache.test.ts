// @vitest-environment happy-dom
import { afterEach, expect, it } from "vitest";
import { agentWorkspaceScope, authorizeLocalCache, clearLocalCache, localCacheScope } from "../local-content-cache";
import { assistantItem, session, toolItem, userItem } from "./fixtures";
import { CliStream } from "./stream";
import { cachedDetails, cachedTranscript, forgetTranscript, persistTranscript, readTail, rememberDetails, rememberTranscript } from "./transcript-cache";

const key = session().key;
const sync = { coreId: "core", bootId: "boot", privacyEpoch: 1, cursor: 1 };
afterEach(() => clearLocalCache());

it("keeps delivery identity while the same Core moves on, never across another login or Core", () => {
  authorizeLocalCache(sync, "login");
  const original = agentWorkspaceScope();
  const sweep = { ...sync, privacyEpoch: 3, callRetention: { since: 1, tasks: ["old"] } };
  authorizeLocalCache(sweep, "login");
  expect(localCacheScope()).not.toBe(original);
  expect(agentWorkspaceScope()).toBe(original);
  authorizeLocalCache({ ...sweep, privacyEpoch: 5, callRetention: { since: 4, tasks: ["old"] } }, "login");
  expect(agentWorkspaceScope()).toBe(original);
  authorizeLocalCache({ ...sweep, privacyEpoch: 6 }, "second");
  const second = agentWorkspaceScope();
  expect(second).not.toBe(original);
  authorizeLocalCache({ ...sweep, coreId: "other", privacyEpoch: 7 }, "second");
  expect(agentWorkspaceScope()).not.toBe(second);
});

it("never advertises the old mark for a changed item or persists tool or thinking bodies", async () => {
  authorizeLocalCache(sync, "login");
  const scope = localCacheScope()!;
  const user = userItem("u", 1), old = assistantItem("a", 2, "初稿");
  const marks = ["a".repeat(64) + ":u", "b".repeat(64) + ":a"];
  const page = { epoch: 1, more: false, items: [user, assistantItem("a", 2, "定稿"), toolItem("tool", 3), { kind: "thinking" as const, id: "t", ts: 4, text: "思考" }, { ...assistantItem("c", 5), replyPhase: "commentary" as const }] };
  persistTranscript(scope, key, page, { marks, items: [user, old] });
  const tail = await readTail(scope, key);
  expect(tail?.items.map(item => item.id)).toEqual(["u", "a"]);
  expect(tail?.marks).toEqual([marks[0], ""]);
  expect(tail?.items[1]).toMatchObject({ text: "定稿" });
  authorizeLocalCache({ ...sync, privacyEpoch: 2 }, "login");
  expect(await readTail(scope, key)).toBeUndefined();
});

it("does not split a projected turn at either the frame or disk limit, or certify stale metadata", async () => {
  authorizeLocalCache(sync, "login");
  const scope = localCacheScope()!;
  const stream = new CliStream();
  const info = { state: "running" as const, startedAt: 1, revision: "new", hasDetails: true };
  const first = { ...userItem("u", 1), turnId: "raw", turnInfo: info };
  const items = [first, ...Array.from({ length: 201 }, (_, i) => ({ ...userItem(`steer:${i}`, i + 2), turnId: "raw" }))];
  const page = { view: "conversation" as const, items, epoch: 1, more: false };
  const old = { items: [{ ...first, turnInfo: { ...info, revision: "old" } }], marks: ["a".repeat(64) + ":u"] };
  rememberTranscript(stream, key, page, old, Date.now());
  expect(cachedTranscript(stream, key)?.items).toEqual(items);
  expect(cachedTranscript(stream, key)?.marks[0]).toBe("");
  persistTranscript(scope, key, page, old);
  expect((await readTail(scope, key))?.items).toEqual(items);
});

it("isolates details by stream, session, epoch and turn and forgets them with the transcript", () => {
  const stream = new CliStream();
  const page = { revision: "v1", items: [toolItem("s", 1)], more: false };
  rememberDetails(stream, key, 1, "a", page);
  expect(cachedDetails(stream, key, 1, "a")).toMatchObject(page);
  expect(cachedDetails(new CliStream(), key, 1, "a")).toBeUndefined();
  expect(cachedDetails(stream, session({ nativeId: "b" }).key, 1, "a")).toBeUndefined();
  expect(cachedDetails(stream, key, 2, "a")).toBeUndefined();
  expect(cachedDetails(stream, key, 1, "b")).toBeUndefined();
  forgetTranscript(stream, key);
  expect(cachedDetails(stream, key, 1, "a")).toBeUndefined();
});

it("retains only two pages of a previously opened execution log", () => {
  const stream = new CliStream();
  const items = Array.from({ length: 103 }, (_, i) => toolItem(`op${i}`, i + 1));
  rememberDetails(stream, key, 2, "long", { items, more: false, revision: "v" });
  expect(cachedDetails(stream, key, 2, "long")).toMatchObject({ items: items.slice(-100), more: true });
});

it("bounds memory by workspace and session and forgets removed sessions", () => {
  const stream = new CliStream();
  const page = { epoch: 1, more: false, items: Array.from({ length: 210 }, (_, i) => userItem(String(i), i + 1)) };
  rememberTranscript(stream, key, page, undefined, Date.now());
  expect(cachedTranscript(stream, key)?.items).toEqual(page.items.slice(-200));
  expect(cachedTranscript(stream, key)?.more).toBe(true);
  expect(cachedTranscript(new CliStream(), key)).toBeUndefined();
  for (let i = 0; i < 8; i++) rememberTranscript(stream, session({ nativeId: `next${i}` }).key, page, undefined, Date.now());
  expect(cachedTranscript(stream, key)).toBeUndefined();
  const lastKey = session({ nativeId: "next7" }).key;
  expect(cachedTranscript(stream, lastKey)).toBeDefined();
  forgetTranscript(stream, lastKey);
  expect(cachedTranscript(stream, lastKey)).toBeUndefined();
});
