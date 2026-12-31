import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { describe, expect, it } from "vitest";
import { MAX_SESSIONS, SUMMARY_MAX, parseCliItems } from "../../../shared/cli-agents.ts";
import { agyRecordItems, agyUserText, deleteAgyConversation, isAgyArchived, scanAgyHistory, setAgyArchived } from "./agy-native.ts";
import { agyOptionValues, modelsFromOutput } from "./agy.ts";

// What AGY 1.5.x records for a message sent after a model switch.
const WRAPPED = `<USER_REQUEST>
hi，测试一下新建会话
</USER_REQUEST>
<ADDITIONAL_METADATA>
The current local time is: 2026-11-26T09:10:07+08:00.
</ADDITIONAL_METADATA>
<USER_SETTINGS_CHANGE>
The user changed setting \`Model Selection\` from None to Gemini 4 Neon (High). No need to comment on this change if the user doesn't ask about it.
</USER_SETTINGS_CHANGE>`;

describe("AGY user input", () => {
  it("keeps only what the user typed", () => {
    expect(agyUserText(WRAPPED)).toBe("hi，测试一下新建会话");
    expect(agyRecordItems({ type: "USER_INPUT", step_index: 3, created_at: "2026-11-26T01:10:07Z", content: WRAPPED }))
      .toEqual([{ id: "agy:3", ts: Date.parse("2026-11-26T01:10:07Z"), seq: 4000, kind: "user", text: "hi，测试一下新建会话" }]);
  });

  it("drops input that is only AGY's own blocks and keeps plain text as it is", () => {
    expect(agyRecordItems({ type: "USER_INPUT", step_index: 4, content: "<ADDITIONAL_METADATA>\nThe current local time is: now.\n</ADDITIONAL_METADATA>" })).toEqual([]);
    expect(agyUserText("native context")).toBe("native context");
    expect(agyUserText("compare <b> and </b>")).toBe("compare <b> and </b>");
  });

  it("leaves the agent's replies alone", () => {
    expect(agyRecordItems({ type: "PLANNER_RESPONSE", step_index: 5, content: "<USER_REQUEST>x</USER_REQUEST>" })[0]).toMatchObject({ kind: "assistant", text: "<USER_REQUEST>x</USER_REQUEST>" });
  });

  it("summarizes known args and caps thinking and unknown tool input to SUMMARY_MAX so the page stays wire-valid", () => {
    const items = agyRecordItems({
      type: "PLANNER_RESPONSE",
      step_index: 85,
      created_at: "2026-11-26T13:37:25Z",
      thinking: "思".repeat(SUMMARY_MAX),
      content: "已完成修改",
      tool_calls: [
        { name: "edit_file", args: { Path: "HarnessMark.tsx", Replacement: "x".repeat(SUMMARY_MAX * 2) } },
        { name: "custom_blob_tool", args: { RawPayload: "y".repeat(SUMMARY_MAX * 2) } },
      ],
    });
    const parsed = parseCliItems(items);
    expect(parsed).not.toBeNull();
    if (!parsed) throw new Error("expected valid wire items");
    expect(parsed).toHaveLength(4);
    expect(parsed[0]).toMatchObject({ kind: "thinking" });
    expect(parsed[1]).toMatchObject({ kind: "assistant", text: "已完成修改" });
    expect(parsed[2]).toMatchObject({ kind: "tool", name: "edit_file", input: "HarnessMark.tsx" });
    expect(parsed[3]).toMatchObject({ kind: "tool", name: "custom_blob_tool" });
    expect(parsed[0].kind === "thinking" && parsed[0].text.length).toBeLessThanOrEqual(SUMMARY_MAX);
    expect(parsed[3].kind === "tool" && parsed[3].input.length).toBeLessThanOrEqual(SUMMARY_MAX);
  });

  it("maps CANCELED planner responses to error tools and an aborted turn marker with monotonic seq", () => {
    const items = agyRecordItems({
      type: "PLANNER_RESPONSE",
      step_index: 244,
      status: "CANCELED",
      created_at: "2026-12-09T14:37:00Z",
      tool_calls: [
        { name: "update_steps", args: { steps: [] } },
        { name: "edit_file", args: { Path: "App.tsx" } },
      ],
    });
    expect(items).toEqual([
      { id: "agy:244:tool:0", ts: Date.parse("2026-12-09T14:37:00Z"), seq: 245002, kind: "tool", name: "update_steps", input: expect.any(String), status: "error" },
      { id: "agy:244:tool:1", ts: Date.parse("2026-12-09T14:37:00Z"), seq: 245003, kind: "tool", name: "edit_file", input: "App.tsx", status: "error" },
      { id: "agy:244:aborted", ts: Date.parse("2026-12-09T14:37:00Z"), seq: 245099, kind: "turn", phase: "aborted" },
    ]);
  });

  it("skips empty 0-step ghost summaries with zero timestamp and no transcript", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "agy-native-test-"));
    try {
      const db = new DatabaseSync(path.join(dir, "conversation_summaries.db"));
      db.exec(`CREATE TABLE conversation_summaries (
        conversation_id TEXT PRIMARY KEY, status TEXT, not_fully_idle INTEGER, killed INTEGER,
        title TEXT, workspace_uris TEXT, last_modified_time TEXT
      )`);
      const ghostId = "2cbe095e-7f88-4d82-b2d2-01bae7106ba2";
      const realId = "c1290c97-1ee2-4f68-8895-b37bf277cf9e";
      const stmt = db.prepare("INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)");
      stmt.run(ghostId, "CASCADE_RUN_STATUS_IDLE", 0, 0, "", JSON.stringify(["/work/wt"]), "0001-01-01 00:00:00+00:00");
      stmt.run(realId, "CASCADE_RUN_STATUS_IDLE", 0, 0, "Real Session", JSON.stringify(["/work/wt"]), "2026-11-26T13:41:57Z");
      db.close();
      const rows = await scanAgyHistory(dir, "linux");
      expect(rows.map((entry) => entry.row.nativeId)).toEqual([realId]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("archives, unarchives and permanently deletes an AGY conversation on disk", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "agy-native-manage-"));
    try {
      const id = "c1290c97-1ee2-4f68-8895-b37bf277cf9e";
      const db = new DatabaseSync(path.join(dir, "conversation_summaries.db"));
      db.exec(`CREATE TABLE conversation_summaries (
        conversation_id TEXT PRIMARY KEY, status TEXT, not_fully_idle INTEGER, killed INTEGER,
        title TEXT, workspace_uris TEXT, last_modified_time TEXT
      )`);
      db.prepare("INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)")
        .run(id, "CASCADE_RUN_STATUS_IDLE", 0, 0, "Archive Me", JSON.stringify(["/work/wt"]), "2026-11-26T13:41:57Z");
      db.close();
      mkdirSync(path.join(dir, "conversations"), { recursive: true });
      mkdirSync(path.join(dir, "brain", id), { recursive: true });
      mkdirSync(path.join(dir, "cache"), { recursive: true });
      writeFileSync(path.join(dir, "conversations", `${id}.pb`), "pb");
      writeFileSync(path.join(dir, "brain", id, "note.md"), "note");
      writeFileSync(path.join(dir, "cache", "conversation_metadata.json"), JSON.stringify({ [id]: { title: "Archive Me" } }));

      expect(await isAgyArchived(dir, id)).toBe(false);
      await setAgyArchived(dir, id, true);
      expect(await isAgyArchived(dir, id)).toBe(true);
      expect((await scanAgyHistory(dir, "linux"))[0]?.row.archived).toBe(true);

      await setAgyArchived(dir, id, false);
      expect(await isAgyArchived(dir, id)).toBe(false);
      expect((await scanAgyHistory(dir, "linux"))[0]?.row.archived).toBeUndefined();

      await deleteAgyConversation(dir, id);
      expect(existsSync(path.join(dir, "conversations", `${id}.pb`))).toBe(false);
      expect(existsSync(path.join(dir, "annotations", `${id}.pbtxt`))).toBe(false);
      expect(existsSync(path.join(dir, "brain", id))).toBe(false);
      expect(await scanAgyHistory(dir, "linux")).toEqual([]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("skips AGY subagent and internal conversations even when present in conversation_summaries", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "agy-native-subagent-"));
    try {
      const parentId = "542b0fe7-ac25-4ebd-9e23-155216f21111";
      const subagentByParent = "d643fc0c-1fff-4f1f-9498-bd2b186666b1";
      const subagentByDepth = "2ee7db63-0ace-456c-80ef-be56d1d076aa";
      const subagentByMeta = "19c8d64a-035c-4f44-b0a6-2b18987a5e15";
      const subagentByLinkTable = "4e4e7ae6-a943-4455-b40e-5d27d81bfeaa";
      const db = new DatabaseSync(path.join(dir, "conversation_summaries.db"));
      db.exec(`CREATE TABLE conversation_summaries (
        conversation_id TEXT PRIMARY KEY, status TEXT, not_fully_idle INTEGER, killed INTEGER,
        title TEXT, workspace_uris TEXT, last_modified_time TEXT,
        agent_name TEXT NOT NULL DEFAULT '', parent_conversation_id TEXT NOT NULL DEFAULT '', nesting_depth INTEGER NOT NULL DEFAULT 0
      )`);
      db.exec("CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL) WITHOUT ROWID");
      const stmt = db.prepare("INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)");
      const ws = JSON.stringify(["/work/mac_ios_sync_review"]);
      stmt.run(parentId, "CASCADE_RUN_STATUS_IDLE", 0, 0, "Mac And iOS Sync", ws, "2026-11-28 15:13:26+00:00", "", "", 0);
      stmt.run(subagentByParent, "CASCADE_RUN_STATUS_IDLE", 0, 0, "", ws, "2026-11-28 14:05:30+00:00", "research", parentId, 1);
      stmt.run(subagentByDepth, "CASCADE_RUN_STATUS_IDLE", 0, 0, "", ws, "2026-11-28 14:04:00+00:00", "browser", "", 1);
      stmt.run(subagentByMeta, "CASCADE_RUN_STATUS_IDLE", 0, 0, "", ws, "2026-11-28 14:03:00+00:00", "", "", 0);
      stmt.run(subagentByLinkTable, "CASCADE_RUN_STATUS_IDLE", 0, 0, "", ws, "2026-11-28 14:02:00+00:00", "", "", 0);
      db.prepare("INSERT INTO conversation_parents VALUES (?, ?)").run(subagentByLinkTable, parentId);
      db.close();
      mkdirSync(path.join(dir, "cache"), { recursive: true });
      writeFileSync(path.join(dir, "cache", "conversation_metadata.json"), JSON.stringify({
        conversations: {
          [parentId]: { summary: { ID: parentId, Title: "Mac And iOS Sync", Internal: false } },
          [subagentByParent]: { is_internal: true },
          [subagentByMeta]: { is_internal: true },
        },
      }));
      const rows = await scanAgyHistory(dir, "linux", true);
      expect(rows.map((entry) => entry.row.nativeId)).toEqual([parentId]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("filters parentless workflow children before the history limit and prevents stale cache re-entry", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "agy-native-workflow-"));
    const file = path.join(dir, "conversation_summaries.db");
    const db = new DatabaseSync(file);
    try {
      db.exec(`CREATE TABLE conversation_summaries (
        conversation_id TEXT PRIMARY KEY, status TEXT DEFAULT 'CASCADE_RUN_STATUS_IDLE',
        not_fully_idle INTEGER DEFAULT 0, killed INTEGER DEFAULT 0, title TEXT DEFAULT '',
        workspace_uris TEXT DEFAULT '["/work/project"]', last_modified_time TEXT,
        agent_name TEXT DEFAULT 'research', parent_conversation_id TEXT DEFAULT '',
        nesting_depth INTEGER DEFAULT 0, raw_summary BLOB
      )`);
      // Synthetic protobuf fields, including multi-byte tags and lengths.
      const uint = (n: number) => Buffer.from(n < 128 ? [n] : [(n & 127) | 128, n >>> 7]);
      const field = (n: number, value: string | Buffer) => {
        const bytes = Buffer.from(value);
        return Buffer.concat([uint(n * 8 + 2), uint(bytes.length), bytes]);
      };
      const summary = (caller: string, tool = "run_workflow") => {
        const call = Buffer.concat([field(1, "call_" + "a".repeat(19)), field(2, tool)]);
        const origin = Buffer.concat([field(1, caller), Buffer.from([16, 145, 1]), field(3, call)]);
        const link = Buffer.concat([Buffer.from([24, 1]), field(1, origin)]);
        return Buffer.concat([field(1, "run_workflow"), field(17, Buffer.concat([field(6, caller), field(12, link)]))]);
      };
      const lead = "13999189-5ebb-42c4-b607-318731696631";
      const other = "8bc68352-5ed3-4b1f-b1a4-f62e76d9b3a0";
      const malformed = "4af8c856-fb1c-4470-86c7-3a335a0366cc";
      const child = (i: number) => `2473e129-72b0-49fe-9df8-${String(i).padStart(12, "0")}`;
      const add = db.prepare("INSERT INTO conversation_summaries (conversation_id, last_modified_time, raw_summary) VALUES (?, ?, ?)");
      const raw = summary(lead);
      db.exec("BEGIN");
      add.run(lead, "2026-11-01T01:00:00Z", raw); // self reference
      add.run(other, "2026-11-01T02:00:00Z", summary(lead, "another_tool"));
      add.run(malformed, "2026-11-01T03:00:00Z", raw.subarray(0, -1));
      for (let i = 0; i < MAX_SESSIONS; i++) add.run(child(i), "2026-11-01T04:00:00Z", i === 0 ? null : raw);
      db.exec("COMMIT");

      const log = path.join(dir, "brain", child(0), ".system_generated", "logs");
      mkdirSync(log, { recursive: true });
      writeFileSync(path.join(log, "transcript.jsonl"), "");
      mkdirSync(path.join(dir, "cache"));
      writeFileSync(path.join(dir, "cache", "conversation_metadata.json"), JSON.stringify({
        conversations: { [child(0)]: { summary: { WorkspaceURIs: ["/work/project"], UpdatedAt: "2026-11-01T04:00:00Z" } } },
      }));
      const visible = async () => (await scanAgyHistory(dir, "linux")).map(({ row }) => row.nativeId);
      expect(await visible()).toEqual([child(0), malformed, other, lead]);
      db.prepare("UPDATE conversation_summaries SET raw_summary = ? WHERE conversation_id = ?").run(raw, child(0));
      expect(await visible()).toEqual([malformed, other, lead]);
      expect(existsSync(path.join(log, "transcript.jsonl"))).toBe(true);
      expect(db.prepare("SELECT count(*) AS n FROM conversation_summaries").get()?.n).toBe(MAX_SESSIONS + 3);
    } finally {
      db.close();
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("derives untitled AGY titles from the first user prompt without falling back to cwd basename", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "agy-native-title-"));
    try {
      const db = new DatabaseSync(path.join(dir, "conversation_summaries.db"));
      db.exec(`CREATE TABLE conversation_summaries (
        conversation_id TEXT PRIMARY KEY, status TEXT, not_fully_idle INTEGER, killed INTEGER,
        title TEXT, workspace_uris TEXT, last_modified_time TEXT
      )`);
      const withPrompt = "11111111-1111-4111-8111-111111111111";
      const withoutPrompt = "22222222-2222-4222-8222-222222222222";
      const stmt = db.prepare("INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)");
      stmt.run(withPrompt, "CASCADE_RUN_STATUS_IDLE", 0, 0, "", JSON.stringify(["/Users/dev"]), "2026-12-29T10:00:00Z");
      stmt.run(withoutPrompt, "CASCADE_RUN_STATUS_IDLE", 0, 0, "", JSON.stringify(["/Users/dev"]), "2026-12-29T09:00:00Z");
      db.close();

      const logDir = path.join(dir, "brain", withPrompt, ".system_generated", "logs");
      mkdirSync(logDir, { recursive: true });
      const wrappedPrompt = `<USER_REQUEST>
<nexbot-memory-context>
相关记忆：测试
</nexbot-memory-context>

本地图片：/Users/dev/shot.png

排查侧边栏标题显示异常
</USER_REQUEST>
<ADDITIONAL_METADATA>
The current local time is: 2026-12-29T10:00:00Z.
</ADDITIONAL_METADATA>`;
      writeFileSync(path.join(logDir, "transcript.jsonl"), [
        JSON.stringify({ type: "USER_INPUT", step_index: 0, content: wrappedPrompt }),
      ].join("\n") + "\n");

      const rows = await scanAgyHistory(dir, "linux");
      const byId = new Map(rows.map((entry) => [entry.row.nativeId, entry.row]));
      expect(byId.get(withPrompt)?.title).toBe("排查侧边栏标题显示异常");
      expect(byId.get(withoutPrompt)?.title).toBe("");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("AGY model catalog parsing", () => {
  it("matches settings.json display names whose generation number appears in the model id", () => {
    const out = [
      "gemini-4-neon-low\tGemini Neon (Low)",
      "gemini-4-neon-medium\tGemini Neon (Medium)",
      "gemini-4-neon-high\tGemini Neon (High)",
      "gemini-4-neon-xhigh\tGemini Neon (XHigh)",
    ].join("\n");
    expect(modelsFromOutput(out, "Gemini 4 Neon (XHigh)", "")).toEqual({
      models: [{ id: "gemini-4-neon", label: "Gemini Neon", efforts: ["low", "medium", "high", "xhigh"] }],
      current: "gemini-4-neon",
      currentEffort: "xhigh",
    });
  });

  it("flattens nested ACP config option groups when collecting thought_level values", () => {
    expect(agyOptionValues([
      { value: "low", name: "Low" },
      { group: "deep", name: "Deep", options: [{ value: "high", name: "High" }, { value: "xhigh", name: "XHigh" }] },
    ])).toEqual(["low", "high", "xhigh"]);
    expect(agyOptionValues([])).toEqual([]);
  });
});
