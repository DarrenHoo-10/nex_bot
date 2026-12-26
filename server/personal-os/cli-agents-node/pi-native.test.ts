import { mkdtemp, readFile, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { expect, it } from "vitest";
import { CLI_COMPACT_TEXT, parseCliItems } from "../../../shared/cli-agents.ts";
import { forkPiHistory, parsePiHistory, piSessionDir, piWriter, piWriters, readPiHistory, samePiSessionFile } from "./pi-native.ts";
import { persistedUnitOf } from "./session-ledger.ts";

const cwd = process.cwd();
const encode = (rows: unknown[]) => rows.map(r => JSON.stringify(r)).join("\r\n");
const header = { type: "session", id: "tree", version: 3, cwd };
const user = { id: "u", parentId: null, type: "message", message: { role: "user", content: [
  { type: "text", text: "hello" }, { type: "image", data: "aGVsbG8=" },
] } };
const old = { type: "message", id: "old", parentId: "u", message: { role: "assistant", content: "obsolete" } };
const answer = { type: "message", id: "a", parentId: "u", message: {
  role: "assistant", provider: "cpa", model: "m", usage: { input: 10, cacheWrite: 5, cacheRead: 15, output: 3 },
  content: [{ type: "thinking", thinking: "thought" }, { type: "text", text: "reply" },
    { type: "toolCall", name: "edit", id: "call", arguments: { path: "/x", oldText: "a", newText: "b" } }],
} };
const result = { type: "message", id: "result", parentId: "a", message: {
  role: "toolResult", toolCallId: "call", content: [{ type: "text", text: "ok" }],
} };

it.each([2, 3])("projects only the v%i active path, including images, usage, diff and historical leaf", version => {
  const raw = encode([{ ...header, version }, user, old, answer, result]) + "\n{";
  const { items, images, row } = parsePiHistory(raw, "file", "dir", 1, undefined, new Map([["cpa/m", 1024]]), true);
  expect(parseCliItems(items)).not.toBeNull();
  expect(items.map(i => i.kind)).toEqual(["user", "thinking", "assistant", "tool"]);
  expect(items.map(i => i.seq)).toEqual([1000, 2000, 2001, 2002]);
  expect(items.at(-1)).toMatchObject({ status: "ok", output: "ok", edits: [{ path: "/x", before: "a", after: "b" }] });
  expect(row.context).toEqual({ used: 30, window: 1024, cacheHitRate: 0.5, totalTokens: 33 });
  expect(items[0]).toMatchObject({ images: [expect.stringMatching(/^history:\d+:[0-9a-f]{64}$/)] });
  expect([...images.values()]).toEqual([{ kind: "inline", value: "aGVsbG8=" }]);
  expect(parsePiHistory(raw, "file", "dir", 1, "old").items.at(-1)).toMatchObject({ text: "obsolete" });
});

it("uses Pi's unified patch and keeps structured edits when only a TUI diff is returned", () => {
  const diff = "-  4 a\n+  4 b";
  const patch = "--- a/x\n+++ b/x\n@@ -4 +4 @@\n-a\n+b\n";
  const parse = (details: object) => parsePiHistory(encode([header, user, answer, {
    ...result, message: { ...result.message, details },
  }]), "file", "dir", 1).items.at(-1);
  expect(parse({ diff, patch })).toMatchObject({ edits: [{ path: "/x", patch }] });
  expect(parse({ diff })).toMatchObject({ edits: [{ path: "/x", before: "a", after: "b" }] });
  expect(parse({ diff, patch: " " })).not.toHaveProperty("edits.0.patch");
});

it("reads v1 messages linearly, including bash, compaction, visible custom messages and interruptions", () => {
  const raw = encode([{ ...header, version: 1 }, user, old, { type: "compaction", tokensBefore: 80 },
    { type: "message", message: { role: "bashExecution", command: "pwd", exitCode: 1 } },
    { type: "branch_summary", summary: "summary" }, { type: "custom_message", display: false, content: "hidden" },
    { type: "custom_message", display: true, content: "shown" },
    { type: "message", message: { role: "assistant", stopReason: "aborted" } }]);
  const { items } = parsePiHistory(raw, "file", "dir", 1);
  expect(items.map(persistedUnitOf)).toEqual([0, 1, 2, 3, 4, 6, 7]);
  expect(items[2]).toMatchObject({ text: expect.stringContaining(CLI_COMPACT_TEXT) });
  expect(items[3]).toMatchObject({ status: "error" });
  expect(items.at(-1)).toMatchObject({ phase: "aborted" });
});

it("forks at the selected entry without abandoned branches, later results or unknown cursors", async () => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "pi-tree-"));
  try {
    const history = parsePiHistory(encode([header, user, old, answer, result]), "parent.jsonl", dir, 1);
    const file = await forkPiHistory(history, cwd, "child", history.items[2].id);
    expect(path.dirname(file)).toBe(piSessionDir(dir, cwd));
    expect((await readPiHistory(dir, file)).header).toMatchObject({ id: "child", parentSession: "parent.jsonl" });
    expect((await readFile(file, "utf8")).trim().split("\n").slice(1).map(s => JSON.parse(s))).toEqual([user, answer]);
    await expect(forkPiHistory(history, cwd, "other", "stale")).rejects.toMatchObject({ code: "invalid" });
  } finally { await rm(dir, { recursive: true, force: true }); }
});

it("never treats another user's image locator as a match", () => {
  const raw = encode([header, user, { ...user, id: "next", parentId: user.id }]);
  const { images, items } = parsePiHistory(raw, "file", "dir", 1, undefined, undefined, true);
  const first = items[0];
  if (first.kind !== "user") throw new Error("missing user");
  const locator = first.images![0];
  expect(images.get(first.id + "\n" + locator)?.value).toBe("aGVsbG8=");
  expect(images.has(items[1].id + "\n" + locator)).toBe(false);
});

it("compares normalized session locations while distinguishing unrelated files", async () => {
  expect(await samePiSessionFile("C:\\data\\Pi\\a.jsonl", "c:/data/pi/A.jsonl", "win32")).toBe(true);
  expect(await samePiSessionFile("/var/folders/x", "/private/var/folders/x", "darwin")).toBe(true);
  expect(await samePiSessionFile("/a/pi.jsonl", "/b/pi.jsonl", "linux")).toBe(false);
});

it("recognizes pi-rpc, quoted paths, trailing prompts and normalized writer working directories", async () => {
  const writers = await piWriters("win32", new Set(), async () => ({ code: 0, stdout: [
    "9 pi-rpc.exe --session tree more words",
    '10 "D:\\Program Files\\pi-rpc.cmd" --session "D:\\my files\\a.jsonl" positional',
    "11 pi-rpc --session-id=tr --mode rpc",
  ].join("\n") }));
  expect(writers.map(w => w.session)).toEqual(["tree", "D:\\my files\\a.jsonl", "tr"]);
  const { row } = parsePiHistory(encode([header, user]), "d:/MY FILES/a.jsonl", "dir", Date.now());
  const session = { ...row, nativeId: "tree-1234" };
  expect(piWriter(session, [writers[0]], "win32")).toBe("explicit");
  expect(piWriter(session, [writers[1]], "win32")).toBe("explicit");
  expect(piWriter(session, [writers[2]], "win32")).toBeNull();
  expect(piWriter({ ...row, cwd: "C:/Work" }, [{ cwd: "c:\\work\\" }], "win32")).toBe("unknown");
  expect(piWriter({ ...row, cwd: "/var/tmp/repo" }, [{ cwd: "/private/var/tmp/repo" }], "darwin")).toBe("unknown");
});

it("excludes managed RPC PIDs and correlates external session flags", async () => {
  const writers = await piWriters("win32", new Set([4]), async () => ({ code: 0,
    stdout: "4 pi --mode rpc --session-id mine\n5 pi --session-id tree\n6 pi --no-session" }));
  const { row } = parsePiHistory(encode([header, user]), "file", "dir", Date.now());
  expect(piWriter(row, writers)).toBe("explicit");
  expect(piWriter({ ...row, nativeId: "mine" }, writers)).toBeNull();
  expect(piWriter(row, [{ cwd }])).toBe("unknown");
});
