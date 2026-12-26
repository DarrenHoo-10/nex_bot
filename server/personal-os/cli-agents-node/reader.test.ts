import { appendFileSync, copyFileSync, mkdtempSync, rmSync, truncateSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { parseCliItem, type CliItem } from "../../../shared/cli-agents.ts";
import type { RowUpdate } from "./items.ts";
import { ConversationIndex } from "./conversation-index.ts";
import { TranscriptReader, type ReaderPage, type TranscriptReaderOptions } from "./reader.ts";

let dir: string;
const readers: TranscriptReader[] = [];
beforeEach(() => {
  dir = mkdtempSync(path.join(os.tmpdir(), "cli-reader-"));
});
afterEach(() => {
  for (const reader of readers.splice(0)) reader.close();
  rmSync(dir, { recursive: true, force: true });
});

const fixture = (name: string) => path.join(import.meta.dirname, "testdata", name);

function userLine(n: number, text = `message ${n}`): string {
  return JSON.stringify({
    type: "user",
    uuid: `u-${String(n).padStart(4, "0")}`,
    timestamp: new Date(Date.UTC(2026, 10, 15, 10, 0, n % 60)).toISOString(),
    message: { role: "user", content: text },
  });
}

function make(file: string, engine: "claude" | "codex" | "agy", extra: Partial<TranscriptReaderOptions> = {}) {
  const items: CliItem[][] = [];
  const resets: ReaderPage[] = [];
  const rows: RowUpdate[] = [];
  const reader = new TranscriptReader({
    path: file,
    engine,
    watch: false,
    pollMs: 60_000,
    onItems: (batch) => items.push(batch),
    onReset: (page) => resets.push(page),
    onRow: (row) => rows.push(row),
    ...extra,
  });
  readers.push(reader);
  return { reader, items, resets, rows };
}

describe("TranscriptReader initial page", () => {
  it("serializes immediate polls behind startup without replaying a v1 Codex history", async () => {
    const file = path.join(dir, "rollout.jsonl");
    const line = (id: string) => JSON.stringify({
      timestamp: "2026-12-26T12:02:11.506Z", type: "event_msg",
      payload: { type: "task_complete", turn_id: id, error: { message: "failed to load workspace requirements: invalid data" } },
    }) + "\n";
    writeFileSync(file, line("history"));
    const { reader, items } = make(file, "codex", { chunkBytes: 64 });
    const [page] = await Promise.all([reader.start(), reader.poll(), reader.poll()]);
    expect(page.items.map(item => item.id)).toEqual(["history:codex-turn-error", "history:ended"]);
    expect(items).toEqual([]);
    appendFileSync(file, line("fresh"));
    await reader.poll();
    expect(items.flat().map(item => item.id)).toEqual(["fresh:codex-turn-error", "fresh:ended"]);
  });

  it("resolves an AGY step cursor with a fresh reader and shows only the wrapped user request", async () => {
    const file = path.join(dir, "steps.jsonl");
    const content = "<USER_REQUEST>hi，测试一下新建会话</USER_REQUEST>\n<ADDITIONAL_METADATA>time</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>model</USER_SETTINGS_CHANGE>";
    writeFileSync(file, [0, 1].map(step_index => JSON.stringify({ type: "USER_INPUT", step_index, content })).join("\n") + "\n");
    const { reader } = make(file, "agy");
    const older = await reader.page({ before: "agy:1" });
    expect(older.items).toMatchObject([{ id: "agy:0", text: "hi，测试一下新建会话" }]);
    expect(older.more).toBe(false);
  });

  it("can page a v2 Codex rollout without starting a live watcher first", async () => {
    const { reader } = make(fixture("codex-rollout-v2.jsonl"), "codex");
    expect((await reader.page({ before: "item-2" })).items.map(item => item.id)).toEqual(["turn-1:started", "item-1"]);
  });

  it("reads a Claude fixture, completes the tool from its result and validates every item", async () => {
    const { reader } = make(fixture("claude-session.jsonl"), "claude");
    const page = await reader.start();
    expect(page.more).toBe(false);
    for (const item of page.items) expect(parseCliItem(item)).not.toBeNull();
    expect(page.items.map((item) => item.kind)).toEqual(["user", "thinking", "assistant", "tool", "assistant"]);
    expect(page.items.find((item) => item.kind === "tool")).toMatchObject({ kind: "tool", name: "Bash", status: "error" });
    expect(page.items[0]).toMatchObject({ kind: "user", text: "Fix the failing test" });
  });

  it("folds a summary into the preceding compaction boundary across a live append, not into the next boundary", async () => {
    const file = path.join(dir, "compact.jsonl");
    const boundary = (uuid: string) => JSON.stringify({ type: "system", subtype: "compact_boundary", uuid, timestamp: "2026-11-26T01:00:00Z" });
    writeFileSync(file, JSON.stringify({ ...JSON.parse(boundary("first")), compactMetadata: { preTokens: 526617, postTokens: 38000 } }) + "\n");
    const { reader, items } = make(file, "claude");
    expect((await reader.start()).items).toMatchObject([{ id: "first", text: "上下文已压缩 · 527K → 38K" }]);
    appendFileSync(file, JSON.stringify({ type: "user", isCompactSummary: true, uuid: "summary", timestamp: "2026-11-26T01:00:01Z" }) + "\n" + boundary("second") + "\n");
    await reader.poll();
    expect(items.flat().map(item => item.id)).toEqual(["second"]);
    expect((await reader.page()).items.map(item => item.id)).toEqual(["first", "second"]);
  });

  it("returns an empty page for a missing file and picks it up when it appears", async () => {
    const file = path.join(dir, "later.jsonl");
    const { reader, items } = make(file, "claude");
    expect(await reader.start()).toEqual({ items: [], more: false });
    writeFileSync(file, `${userLine(1)}\n`);
    await reader.poll();
    expect(items.flat().map((item) => item.id)).toEqual(["u-0001"]);
  });

  it("returns only the newest page and flags that more exists", async () => {
    const file = path.join(dir, "big.jsonl");
    writeFileSync(file, Array.from({ length: 100 }, (_, i) => userLine(i + 1)).join("\n") + "\n");
    const { reader } = make(file, "claude", { chunkBytes: 128 });
    const page = await reader.start();
    expect(page.items).toHaveLength(40);
    expect(page.more).toBe(true);
    expect(page.items[0].id).toBe("u-0061");
    expect(page.items[39].id).toBe("u-0100");
  });
});

describe("TranscriptReader tail", () => {
  it("emits appended lines once and holds a partial last line until it is complete", async () => {
    const file = path.join(dir, "tail.jsonl");
    writeFileSync(file, `${userLine(1)}\n`);
    const { reader, items } = make(file, "claude");
    await reader.start();
    const second = userLine(2);
    appendFileSync(file, second.slice(0, 30));
    await reader.poll();
    expect(items).toHaveLength(0);
    appendFileSync(file, `${second.slice(30)}\n${userLine(3)}\n`);
    await reader.poll();
    expect(items.flat().map((item) => item.id)).toEqual(["u-0002", "u-0003"]);
    await reader.poll();
    expect(items).toHaveLength(1);
  });

  it("splits a multi-byte character across reads without corrupting it", async () => {
    const file = path.join(dir, "utf8.jsonl");
    writeFileSync(file, "");
    const { reader, items } = make(file, "claude", { chunkBytes: 64 });
    await reader.start();
    const text = "你好".repeat(60);
    appendFileSync(file, `${userLine(1, text)}\n`);
    await reader.poll();
    expect(items.flat()[0]).toMatchObject({ text });
  });

  it("completes a running tool item that came from the initial page and emits the update", async () => {
    const file = path.join(dir, "tool.jsonl");
    const assistant = JSON.stringify({
      type: "assistant",
      uuid: "a-1",
      timestamp: "2026-11-15T10:00:00.000Z",
      message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_9", name: "Read", input: { file_path: "/x" } }] },
    });
    writeFileSync(file, `${assistant}\n`);
    const { reader, items } = make(file, "claude");
    const page = await reader.start();
    expect(page.items[0]).toMatchObject({ kind: "tool", status: "running" });
    appendFileSync(
      file,
      JSON.stringify({
        type: "user",
        uuid: "u-2",
        timestamp: "2026-11-15T10:00:01.000Z",
        message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_9", content: "ok" }] },
      }) + "\n",
    );
    await reader.poll();
    const updated = items.flat().filter((item) => item.kind === "tool");
    expect(updated).toHaveLength(1);
    expect(updated[0]).toMatchObject({ id: page.items[0].id, status: "ok" });
  });

  it("counts invalid JSON lines and keeps going", async () => {
    const file = path.join(dir, "bad.jsonl");
    writeFileSync(file, `${userLine(1)}\nnot json\n${userLine(2)}\n`);
    const { reader } = make(file, "claude");
    const page = await reader.start();
    expect(page.items.map((item) => item.id)).toEqual(["u-0001", "u-0002"]);
    expect(reader.parseErrors).toBe(1);
    appendFileSync(file, "{broken\n");
    await reader.poll();
    expect(reader.parseErrors).toBe(2);
  });

  it("resets with a fresh page when the file is truncated", async () => {
    const file = path.join(dir, "trunc.jsonl");
    writeFileSync(file, `${userLine(1)}\n${userLine(2)}\n${userLine(3)}\n`);
    const { reader, resets, items } = make(file, "claude");
    await reader.start();
    truncateSync(file, 0);
    writeFileSync(file, `${userLine(9)}\n`);
    await reader.poll();
    expect(resets).toHaveLength(1);
    expect(resets[0].items.map((item) => item.id)).toEqual(["u-0009"]);
    expect(items).toHaveLength(0);
    appendFileSync(file, `${userLine(10)}\n`);
    await reader.poll();
    expect(items.flat().map((item) => item.id)).toEqual(["u-0010"]);
  });

  it("follows appends through fs.watch and the stat fallback", async () => {
    const file = path.join(dir, "watch.jsonl");
    writeFileSync(file, `${userLine(1)}\n`);
    let seen: (() => void) | null = null;
    const got = new Promise<void>((resolve) => {
      seen = resolve;
    });
    const { reader } = make(file, "claude", { watch: true, pollMs: 25, onItems: () => seen?.() });
    await reader.start();
    appendFileSync(file, `${userLine(2)}\n`);
    await Promise.race([got, new Promise((_, reject) => setTimeout(() => reject(new Error("no event")), 5000))]);
  });

  it("stops emitting after close()", async () => {
    const file = path.join(dir, "close.jsonl");
    writeFileSync(file, `${userLine(1)}\n`);
    const { reader, items } = make(file, "claude");
    await reader.start();
    reader.close();
    appendFileSync(file, `${userLine(2)}\n`);
    await reader.poll();
    expect(items).toHaveLength(0);
  });
});

describe("TranscriptReader paging", () => {
  async function pagedAll(reader: TranscriptReader, first: ReaderPage, limit: number): Promise<CliItem[]> {
    let all = [...first.items];
    let more = first.more;
    while (more) {
      const page = await reader.page({ before: all[0].id, limit });
      expect(page.items.length).toBeGreaterThan(0);
      all = [...page.items, ...all];
      more = page.more;
    }
    return all;
  }

  it("walks back to the start with no gaps or duplicates", async () => {
    const file = path.join(dir, "pages.jsonl");
    writeFileSync(file, Array.from({ length: 130 }, (_, i) => userLine(i + 1)).join("\n") + "\n");
    const { reader } = make(file, "claude", { chunkBytes: 200 });
    const first = await reader.start();
    const all = await pagedAll(reader, first, 25);
    expect(all.map((item) => item.id)).toEqual(Array.from({ length: 130 }, (_, i) => `u-${String(i + 1).padStart(4, "0")}`));
  });

  it("fills a page with distinct items when every tool's result sits next to its call", async () => {
    // a tool call and its result map to the same item twice; a page of tool-heavy turns
    // must still hold `limit` items and say that older turns exist
    const lines: string[] = [];
    for (let turn = 1; turn <= 3; turn += 1) {
      lines.push(userLine(turn, `turn ${turn}`));
      for (let n = 0; n < 30; n += 1) {
        const id = `t${turn}-${n}`;
        lines.push(JSON.stringify({ type: "assistant", uuid: `a-${id}`, message: { content: [{ type: "tool_use", id, name: "Bash", input: { command: "ls" } }] } }));
        lines.push(JSON.stringify({ type: "user", uuid: `r-${id}`, message: { content: [{ type: "tool_result", tool_use_id: id, content: "ok" }] } }));
      }
    }
    const file = path.join(dir, "tools.jsonl");
    writeFileSync(file, lines.join("\n") + "\n");
    const { reader } = make(file, "claude");
    const first = await reader.start();
    expect(first.items).toHaveLength(40);
    expect(first.more).toBe(true);
    const all = await pagedAll(reader, first, 40);
    expect(all.filter((item) => item.kind === "user").map((item) => item.kind === "user" && item.text)).toEqual(["turn 1", "turn 2", "turn 3"]);
    expect(new Set(all.map((item) => item.id)).size).toBe(all.length);
    expect(all).toHaveLength(93);
  });

  it("returns an empty page for an unknown id", async () => {
    const file = path.join(dir, "unknown.jsonl");
    writeFileSync(file, `${userLine(1)}\n`);
    const { reader } = make(file, "claude");
    await reader.start();
    expect(await reader.page({ before: "nope" })).toEqual({ items: [], more: false });
  });

  it("includes items appended after start and honours the limit", async () => {
    const file = path.join(dir, "grow.jsonl");
    writeFileSync(file, Array.from({ length: 10 }, (_, i) => userLine(i + 1)).join("\n") + "\n");
    const { reader } = make(file, "claude");
    await reader.start();
    appendFileSync(file, `${userLine(11)}\n`);
    await reader.poll();
    const page = await reader.page({ limit: 3 });
    expect(page.items.map((item) => item.id)).toEqual(["u-0009", "u-0010", "u-0011"]);
    expect(page.more).toBe(true);
  });

  it("completes a tool on an older page from a result that sits on a newer page", async () => {
    const file = path.join(dir, "span.jsonl");
    const lines: string[] = [];
    lines.push(
      JSON.stringify({
        type: "assistant",
        uuid: "a-1",
        timestamp: "2026-11-15T10:00:00.000Z",
        message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_1", name: "Bash", input: { command: "ls" } }] },
      }),
    );
    for (let i = 1; i <= 60; i += 1) lines.push(userLine(i));
    lines.push(
      JSON.stringify({
        type: "user",
        uuid: "u-res",
        timestamp: "2026-11-15T10:01:00.000Z",
        message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_1", content: "done" }] },
      }),
    );
    writeFileSync(file, lines.join("\n") + "\n");
    const { reader } = make(file, "claude");
    const first = await reader.start();
    expect(first.items.some((item) => item.kind === "tool")).toBe(false);
    const older = await reader.page({ before: first.items[0].id, limit: 100 });
    expect(older.items.find((item) => item.kind === "tool")).toMatchObject({ status: "ok" });
  });

  it("assigns strictly monotonic byte-offset seq, preserves tool_use seq on tool_result, and bumps epoch on reset", async () => {
    const file = path.join(dir, "seq.jsonl");
    writeFileSync(
      file,
      [
        userLine(1, "first"),
        JSON.stringify({
          type: "assistant",
          uuid: "a-1",
          timestamp: "2026-11-15T10:00:01.000Z",
          message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_seq", name: "Bash", input: { command: "pwd" } }] },
        }),
        userLine(2, "second"),
      ].join("\n") + "\n",
    );
    const { reader, items, resets } = make(file, "claude");
    const first = await reader.start();
    expect(reader.epoch).toBe(1);
    const seqs = first.items.map((item) => item.seq ?? 0);
    expect(seqs.every((seq) => seq > 0)).toBe(true);
    expect(seqs[0]!).toBeLessThan(seqs[1]!);
    expect(seqs[1]!).toBeLessThan(seqs[2]!);
    const toolId = first.items[1]!.id;
    const toolSeq = seqs[1]!;

    // Appending a tool_result keeps the original tool_use seq instead of moving it to the tail
    appendFileSync(
      file,
      JSON.stringify({
        type: "user",
        uuid: "r-1",
        timestamp: "2026-11-15T10:00:05.000Z",
        message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_seq", content: "/work" }] },
      }) + "\n",
    );
    await reader.poll();
    const updatedTool = items.flat().find((item) => item.id === toolId);
    expect(updatedTool).toMatchObject({ kind: "tool", status: "ok", seq: toolSeq });

    // Truncating the file bumps epoch and fires onReset
    writeFileSync(file, `${userLine(1, "rewound")}\n`);
    await reader.poll();
    expect(resets).toHaveLength(1);
    expect(reader.epoch).toBe(2);
  });
});

describe("device-local conversation index", () => {
  it("keeps the whole turn across thousands of records and joins a distant tool result without sending its log", async () => {
    const file = path.join(dir, "long-turn.jsonl");
    const finalText = "完整正文".repeat(1024);
    const lines = Array.from({ length: 22 }, (_, i) => userLine(i + 1));
    const assistant = (uuid: string, part: object) => JSON.stringify({ type: "assistant", uuid, message: { content: [part] } });
    lines.push(assistant("call", { type: "tool_use", id: "call-1", name: "Read", input: { file_path: "plan" } }));
    for (let n = 0; n < 3200; n++) lines.push(assistant(`s${n}`, { type: "thinking", thinking: `internal ${n}` }));
    lines.push(JSON.stringify({ type: "user", uuid: "result", message: { content: [{ type: "tool_result", tool_use_id: "call-1", content: "done" }] } }));
    lines.push(assistant("answer", { type: "text", text: finalText }));
    writeFileSync(file, lines.join("\n") + "\n");
    const { reader } = make(file, "claude", { chunkBytes: 16384 });
    await reader.start();
    const index = new ConversationIndex({ reader }, false);
    await index.load();
    const first = index.snapshot();
    expect(first.more).toBe(true);
    expect(first.items.filter(item => item.turnInfo)).toHaveLength(20);
    expect(first.items[0].turnId).toBe("u-0003");
    expect(first.items.at(-1)).toMatchObject({ turnId: "u-0022", kind: "assistant", text: finalText });
    expect(first.items.some(item => item.kind === "tool" || item.kind === "thinking")).toBe(false);
    const older = await index.read({ view: "conversation", before: first.items[0].turnId });
    expect(older.items.map(item => item.id)).toEqual(["u-0001", "u-0002"]);
    expect(older.more).toBe(false);
    const detail = { view: "detail", turnId: "u-0022" } as const;
    let page = await index.read(detail);
    expect(page.items).toHaveLength(50);
    const ids: string[] = [];
    for (;;) {
      ids.unshift(...page.items.map(item => item.id));
      if (!page.more) break;
      page = await index.read({ ...detail, before: page.items[0].id });
    }
    expect(page.items[0]).toMatchObject({ id: "call:0", kind: "tool", status: "ok", output: "done" });
    expect(ids).toEqual(["call:0", ...Array.from({ length: 3200 }, (_, i) => `s${i}:0`)]);
    expect(await index.read({ ...detail, before: "unknown" })).toEqual({ items: [], more: false });
    expect(await index.read({ view: "conversation", before: "unknown" })).toEqual({ items: [], more: false });
    // Once the next turn seals the big one, its log can be reopened by the successor cursor.
    appendFileSync(file, `${userLine(23)}\n`);
    await reader.poll();
    const tail = await reader.page({ limit: 1 });
    expect(index.append(tail.items).removeIds).toBeUndefined();
    expect((await index.read(detail)).items.at(-1)?.id).toBe("s3199:0");
    index.close();
  });

  it("does not re-expand a settled turn's streaming/thinking output when state flips active before the next prompt arrives", async () => {
    const raw: CliItem[] = [
      { kind: "user", id: "u1", ts: 1, seq: 1, text: "first question" },
      { kind: "thinking", id: "th1", ts: 2, seq: 2, text: "internal reasoning step" },
      { kind: "assistant", id: "a1", ts: 3, seq: 3, text: "Checking files first..." },
      { kind: "tool", id: "t1", ts: 4, seq: 4, name: "Read", input: "a.ts", status: "ok", output: "ok" },
      { kind: "assistant", id: "a2", ts: 5, seq: 5, text: "Final answer for turn 1." },
    ];
    const index = new ConversationIndex({ page: async () => ({ items: [...raw], more: false }) }, true);
    await index.load();
    // While turn 1 runs, thinking and intermediate assistant prose are visible.
    expect(index.snapshot().items.map(item => item.id)).toEqual(["u1", "th1", "a1", "a2"]);
    // When turn 1 ends, thinking and intermediate prose collapse into details.
    const ended = index.state(false);
    expect(ended.removeIds).toEqual(["th1", "a1"]);
    expect(index.snapshot().items.map(item => item.id)).toEqual(["u1", "a2"]);
    expect(index.snapshot().items[0].turnInfo?.state).toBe("ended");

    // Sending a follow-up flips session state to running before the new user prompt hits the transcript:
    // turn 1 must stay settled without flashing its collapsed thinking/streaming blocks back in.
    expect(index.state(true)).toEqual({ items: [] });
    expect(index.snapshot().items.map(item => item.id)).toEqual(["u1", "a2"]);

    // A slash-command bookkeeping record before the next prompt also must not re-open turn 1.
    const cmd: CliItem = { kind: "user", id: "cmd1", ts: 6, seq: 6, text: "<command-name>/model</command-name>" };
    raw.push(cmd);
    expect(await index.refresh({ items: [...raw], more: false })).toEqual({ items: [] });
    expect(index.snapshot().items.map(item => item.id)).toEqual(["u1", "a2"]);

    // Once the follow-up prompt lands, only the new turn is emitted as running; turn 1 stays ended.
    const u2: CliItem = { kind: "user", id: "u2", ts: 7, seq: 7, text: "follow-up question" };
    raw.push(u2);
    const nextTurn = await index.refresh({ items: [...raw], more: false });
    expect(nextTurn.removeIds).toBeUndefined();
    expect(nextTurn.items).toMatchObject([{ id: "u2", turnId: "u2", turnInfo: { state: "running" } }]);
    expect(index.snapshot().items.map(item => item.id)).toEqual(["u1", "a2", "u2"]);

    // Reverse order: if a new prompt lands while still inactive, flipping active marks that prompt-only turn running.
    expect(index.state(false).items[0]).toMatchObject({ id: "u2", turnInfo: { state: "ended" } });
    const u3: CliItem = { kind: "user", id: "u3", ts: 8, seq: 8, text: "third question" };
    raw.push(u3);
    await index.refresh({ items: [...raw], more: false });
    const activated = index.state(true);
    expect(activated.items).toMatchObject([{ id: "u3", turnId: "u3", turnInfo: { state: "running" } }]);

    // False-idle recovery: if a settled turn genuinely receives new agent work after turning active, it resumes streaming.
    const a3: CliItem = { kind: "assistant", id: "a3", ts: 9, seq: 9, text: "partial reply" };
    raw.push(a3);
    await index.refresh({ items: [...raw], more: false });
    index.state(false);
    expect(index.state(true)).toEqual({ items: [] });
    const t3: CliItem = { kind: "tool", id: "t3", ts: 10, seq: 10, name: "Read", input: "b.ts", status: "running" };
    raw.push(t3);
    const resumed = await index.refresh({ items: [...raw], more: false });
    expect(resumed.items.some(item => item.id === "u3" && item.turnInfo?.state === "running")).toBe(true);
    index.close();
  });
});

describe("TranscriptReader Codex", () => {
  it("reads a legacy rollout", async () => {
    const { reader } = make(fixture("codex-rollout-legacy.jsonl"), "codex");
    const page = await reader.start();
    for (const item of page.items) expect(parseCliItem(item)).not.toBeNull();
    const kinds = page.items.map((item) => item.kind);
    expect(kinds).toContain("user");
    expect(kinds).toContain("tool");
    expect(kinds).toContain("assistant");
    expect(page.items.filter((item) => item.kind === "user")).toHaveLength(1);
    expect(page.items.find((item) => item.kind === "user")).toMatchObject({ text: "List the files" });
    expect(page.items.find((item) => item.kind === "tool")).toMatchObject({ status: "ok" });
  });

  it("reads a v2 rollout from item_completed events only", async () => {
    const { reader } = make(fixture("codex-rollout-v2.jsonl"), "codex");
    const page = await reader.start();
    for (const item of page.items) expect(parseCliItem(item)).not.toBeNull();
    expect(page.items.filter((item) => item.kind === "user")).toHaveLength(1);
    expect(page.items.filter((item) => item.kind === "assistant")).toHaveLength(1);
    expect(page.items.find((item) => item.kind === "tool")).toMatchObject({ status: "ok" });
  });

  it("keeps the epoch for an append while closed but advances on a rewind while closed", async () => {
    const file = path.join(dir, "reopen.jsonl");
    writeFileSync(file, userLine(1) + "\n");
    const first = make(file, "claude", { initialEpoch: 3 }).reader;
    await first.start();
    const beforeAppend = first.checkpoint;
    first.close();
    appendFileSync(file, userLine(2) + "\n");
    const second = make(file, "claude", { initialEpoch: 3 }).reader;
    await second.start(beforeAppend);
    expect(second.epoch).toBe(3);
    const beforeRewind = second.checkpoint;
    second.close();
    writeFileSync(file, userLine(3) + "\n");
    const last = make(file, "claude", { initialEpoch: 3 }).reader;
    expect(await last.start(beforeRewind)).toMatchObject({ items: [{ id: "u-0003" }] });
    expect(last.epoch).toBe(4);
  });

  it("recognizes a split v2 marker and increments the resumed epoch just once", async () => {
    const file = path.join(dir, "partial.jsonl");
    writeFileSync(file, "");
    const { reader, resets } = make(file, "codex", { initialEpoch: 4 });
    await reader.start();
    appendFileSync(file, '{"type":"event_msg","payload":{"type":"item_comp');
    await reader.poll();
    expect(reader.epoch).toBe(4);
    appendFileSync(file, 'leted","item":{"type":"AgentMessage","text":"done","phase":"final_answer"}}}\n');
    await reader.poll();
    expect(reader.epoch).toBe(5);
    expect(resets).toMatchObject([{ items: [{ kind: "assistant", text: "done", replyPhase: "final" }] }]);
  });

  it("switches to v2 and resets when the first item_completed event is appended", async () => {
    const file = path.join(dir, "rollout.jsonl");
    copyFileSync(fixture("codex-rollout-legacy.jsonl"), file);
    const { reader, resets, items } = make(file, "codex");
    await reader.start();
    appendFileSync(
      file,
      JSON.stringify({
        timestamp: "2026-11-15T10:01:00.000Z",
        type: "event_msg",
        payload: {
          type: "item_completed",
          thread_id: "t",
          turn_id: "x",
          item: { type: "UserMessage", id: "item-9", content: [{ type: "text", text: "again" }] },
        },
      }) + "\n",
    );
    await reader.poll();
    expect(resets).toHaveLength(1);
    expect(items).toHaveLength(0);
    expect(resets[0].items.some((item) => item.kind === "user" && item.text === "again")).toBe(true);
  });

  it("seeks <segment>:<offset>:codex-turn-error directly during cold paging when turn_id is absent", async () => {
    const file = path.join(dir, "cold-codex.jsonl");
    const firstLine = JSON.stringify({
      timestamp: "2026-11-15T10:00:00.000Z",
      type: "response_item",
      payload: { type: "message", role: "user", content: [{ type: "input_text", text: "before failure" }] },
    }) + "\n";
    const secondLine = JSON.stringify({
      timestamp: "2026-11-15T10:00:01.000Z",
      type: "event_msg",
      payload: {
        type: "task_complete",
        last_agent_message: null,
        error: { message: "failed to load workspace requirements: invalid data", codex_error_info: "other" },
      },
    }) + "\n";
    writeFileSync(file, firstLine + secondLine);
    const warm = make(file, "codex").reader;
    const newest = await warm.page({ limit: 2 });
    expect(newest.items).toMatchObject([
      { kind: "notice", id: `cold-codex:${Buffer.byteLength(firstLine)}:codex-turn-error`, level: "error", text: "Codex 无法加载工作区要求" },
      { kind: "turn", id: `cold-codex:${Buffer.byteLength(firstLine)}`, phase: "ended" },
    ]);
    // A brand-new cold reader has an empty id cache and must still seek directly by offset.
    const cold = make(file, "codex").reader;
    const older = await cold.page({ before: newest.items[0].id, limit: 10 });
    expect(older.more).toBe(false);
    expect(older.items).toMatchObject([{ kind: "user", text: "before failure" }]);
  });
});
