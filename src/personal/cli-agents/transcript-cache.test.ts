// @vitest-environment happy-dom
import { afterEach, expect, it } from "vitest";
import { authorizeLocalCache, clearLocalCache, localCacheScope } from "../local-content-cache";
import { assistantItem, session, toolItem, userItem } from "./fixtures";
import { CliStream } from "./stream";
import { cachedTranscript, forgetTranscript, persistTranscript, readTail, rememberTranscript } from "./transcript-cache";

const key = session().key;
const sync = { coreId: "core", bootId: "boot", privacyEpoch: 1, cursor: 1 };
afterEach(() => clearLocalCache());

it("never advertises the old mark for a changed item or persists tool or thinking bodies", async () => {
  authorizeLocalCache(sync, "login");
  const scope = localCacheScope()!;
  const user = userItem("u", 1), old = assistantItem("a", 2, "初稿");
  const marks = ["a".repeat(64) + ":u", "b".repeat(64) + ":a"];
  const page = { epoch: 1, more: false, items: [user, assistantItem("a", 2, "定稿"), toolItem("tool", 3), { kind: "thinking" as const, id: "t", ts: 4, text: "思考" }] };
  persistTranscript(scope, key, page, { marks, items: [user, old] });
  const tail = await readTail(scope, key);
  expect(tail?.items.map(item => item.id)).toEqual(["u", "a"]);
  expect(tail?.marks).toEqual([marks[0], ""]);
  expect(tail?.items[1]).toMatchObject({ text: "定稿" });
  authorizeLocalCache({ ...sync, privacyEpoch: 2 }, "login");
  expect(await readTail(scope, key)).toBeUndefined();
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
