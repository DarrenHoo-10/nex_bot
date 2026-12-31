import { readFileSync } from "node:fs";
import test from "node:test";
import { Bridge } from "../bridge.ts";
import { Pipe } from "../protocol.ts";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createHash, randomUUID } from "node:crypto";
import type { Entry, Frame, Input, Snapshot, Start } from "../protocol.ts";

const builtins = JSON.parse(readFileSync(new URL("../../crates/core-runner/src/tools.json", import.meta.url), "utf8")) as Start["tools"];

test("Core advertises builtin broker and computer_use declarations in prompt order", () => {
  assert.deepEqual(builtins.map((tool) => tool.name), ["broker", "computer_use"]);
  for (const tool of builtins) {
    assert.ok(typeof tool.description === "string" && tool.description.length > 0);
    assert.ok(tool.inputSchema && typeof tool.inputSchema === "object");
  }
});

function input(eventId: string, seq: number): Input {
  return { eventId, seq, requestHash: "hash-" + seq, delivery: "prompt", content: [{ type: "text", text: eventId }] };
}
function fixture(): Snapshot {
  const base = { schema_version: 1 as const, conversation_id: "c", created_ms: 1000, source_ref: null };
  const events: Entry[] = [
    { ...base, event_id: "root", seq: 0, parent_id: null, kind: "session_start", payload: { model: "mock" } },
    { ...base, event_id: "old", seq: 1, parent_id: "root", kind: "input",
      payload: { input_seq: 0, request_hash: "old", delivery: "prompt", content: [{ type: "text", text: "covered history" }] } },
    { ...base, event_id: "fork", seq: 2, parent_id: "old", kind: "branch", payload: { from_event_id: "old", branch_id: "alt" } },
    { ...base, event_id: "masked", seq: 3, parent_id: "fork", kind: "redaction",
      payload: { event_ids: ["masked"], privacy_epoch: 1, reason: "forgotten" } },
    { ...base, event_id: "note", seq: 4, parent_id: "masked", kind: "handover",
      payload: { from: 1, through: 1, source_first_id:"old",source_last_id:"old",source_first_ms:1000,source_last_ms:1000,history_through:1,summary: "prior summary", checkpoint: "x", keep_from: "masked", episode: "episode" } },
  ];
  return { schema_version: 1, events, applied_input_ids: [], consumed_input_ids: [], progress_length: 0,
    checkpoint: { schema_version: 1, through: 4, branch_head: "note", branch_id: "alt", summary_id: "note", model: "mock", privacy_epoch: 1,
      conversation_id: "c", pending_call_ids: [], pending_input_ids: [] } };
}
function withUncoveredTurns(history: Snapshot, repeat = 800): Snapshot {
  const base = { schema_version: 1 as const, conversation_id: "c", created_ms: 2000, source_ref: null };
  let seq = history.checkpoint.through;
  let parent = history.checkpoint.branch_head;
  const push = (event_id: string, kind: Entry["kind"], payload: Record<string, unknown>) => {
    seq += 1;
    history.events.push({ ...base, event_id, seq, parent_id: parent, kind, payload } as Entry);
    parent = event_id;
  };
  push("older-in", "input", { input_seq: 1, request_hash: "h-older", delivery: "prompt", content: [{ type: "text", text: "earlier context ".repeat(repeat) }] });
  push("older-out", "assistant", { content: [{ type: "text", text: "earlier reply ".repeat(repeat) }] });
  push("mid-in", "input", { input_seq: 2, request_hash: "h-mid", delivery: "prompt", content: [{ type: "text", text: "second turn question" }] });
  push("mid-out", "assistant", { content: [{ type: "text", text: "second turn answer" }] });
  push("recent-in", "input", { input_seq: 3, request_hash: "h-recent", delivery: "prompt", content: [{ type: "text", text: "recent question" }] });
  push("recent-out", "assistant", { content: [{ type: "text", text: "recent answer" }] });
  history.checkpoint.through = seq;
  history.checkpoint.branch_head = parent;
  return history;
}

async function mockModel(replies: string[]) {
  const requests: { body: string; auth?: string; headers: typeof import("node:http").IncomingMessage.prototype.headers }[] = [];
  const server = createServer(async (req, res) => {
    const body = [];
    for await (const bytes of req) body.push(bytes);
    requests.push({ body: Buffer.concat(body).toString(), auth: req.headers.authorization, headers: req.headers });
    const answer = replies.shift();
    if (answer?.startsWith("status-")) {
      res.writeHead(Number(answer.slice(7)));
      return res.end("private fixture body");
    }
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    if (req.url?.includes("messages")) {
      const event = (type: string, data: object) => res.write("event: " + type + "\ndata: " + JSON.stringify({ type, ...data }) + "\n\n");
      event("message_start", { message: { type: "message", id: "msg", role: "assistant", content: [], model: "mock", usage: { input_tokens: 12, output_tokens: 0 } } });
      event("content_block_start", { index: 0, content_block: { type: "text", text: "" } });
      event("content_block_delta", { index: 0, delta: { type: "text_delta", text: answer } });
      event("content_block_stop", { index: 0 });
      event("message_delta", { delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } });
      event("message_stop", {});
      return res.end();
    }
    const chunk = (delta: unknown, finish_reason: string | null) => {
      const data = { id: "model-1", object: "chat.completion.chunk", created: 123, model: "mock",
        choices: [{ index: 0, delta, finish_reason }], ...(finish_reason && { usage: answer === "overflow" ? { prompt_tokens: 128000, completion_tokens: 0, total_tokens: 128000 } : { prompt_tokens: 15, completion_tokens: 6, total_tokens: 21 } }) };
      res.write("data: " + JSON.stringify(data) + "\n\n");
    };
    if (answer === "overflow") {
      chunk({ role: "assistant", content: "" }, null);
      chunk({}, "length");
    } else if (answer === "pc" || answer === "pair") {
      const calls = Array.from({ length: answer === "pc" ? 1 : 2 }, (_, index) => ({ index, id: "call" + index, type: "function",
        function: { name: "computer_use", arguments: JSON.stringify({ deviceId: "fixture", operation: "tools" }) } }));
      chunk({ role: "assistant", tool_calls: calls }, null);
      chunk({}, "tool_calls");
    } else if (answer === "call" || answer === "extension") {
      chunk({ role: "assistant", content: "working", tool_calls: [{ index: 0, id: "tool1", type: "function",
        function: { name: answer === "extension" ? "lookup" : "broker", arguments: JSON.stringify({ action: "tool.search" }) } }] }, null);
      chunk({}, "tool_calls");
    } else {
      chunk({ role: "assistant", content: answer }, null);
      chunk({}, "stop");
    }
    res.end("data: [DONE]\n\n");
  });
  // Windows can allocate an ephemeral port on the Fetch blocked-port list.
  for (let attempt = 0; attempt < 32; attempt++) {
    await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
    const addr = server.address();
    assert(addr && typeof addr !== "string");
    if (![1719,1720,1723,2049,3659,4045,4190,5060,5061,6000,6566,6665,6666,6667,6668,6669,6679,6697,10080].includes(addr.port)) {
      return { requests, endpoint: "http://127.0.0.1:" + addr.port + "/v1", close: () => server.close() };
    }
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
  throw new Error("No usable loopback port");
}

type Options = { override?: Partial<Start>; failure?: string; interrupted?: boolean; large?: boolean; stub?: boolean; interrupt?: boolean; late?: Input; maintain?: boolean; liveTool?: boolean; extension?: boolean; unknown?: boolean; steer?: Input };
async function attempt(history: Snapshot, endpoint: string, inputs: Input[], opt: Options = {}) {
  const home = await mkdtemp(join(tmpdir(), "pi-fixture-"));
  const entry = fileURLToPath(new URL(opt.stub ? "./substitute.ts" : "../index.ts", import.meta.url));
  const child = spawn(process.execPath, [entry], { cwd: home, env: { SystemRoot: process.env.SystemRoot,
    HOME: home, TEMP: home, TMP: home, USERPROFILE: home, PI_CODING_AGENT_DIR: join(home, "pi") } });
  const closed = new Promise<number | null>(resolve => child.once("close", resolve));
  const timer = setTimeout(() => child.kill(), 45000);
  child.stderr.resume();
  let seq = 0, received = 0;
  const frames: Frame[] = [];
  const run = randomUUID();
  let base: string = run;
  function send(type: string, payload: unknown, requestId?: string) {
    const bytes = Buffer.from(JSON.stringify({ v: 1, run, generation: 2, seq: ++seq, requestId, type, payload }));
    const header = Buffer.alloc(4);
    header.writeUInt32BE(bytes.length);
    child.stdin.write(Buffer.concat([header, bytes]));
  }
  const ids = new Set([...history.checkpoint.pending_input_ids, ...inputs.map(item => item.eventId)]);
  history.checkpoint.pending_input_ids = [...ids];
  const start: Start = { conversationId: "c", mode: opt.maintain ? "maintain" : "answer",
    ...(opt.maintain ? { maintainReason: "prepare" } : { taskId: "task" }), model: "mock", provider: "openai",
    apiProtocol: "openai_completions", authScheme: "bearer", blockedRanges: [],
    inputs, taskInputIds: [...ids], contextWindow: 128000, maxOutputTokens: 4096, policyRef: "local",
    tools: opt.extension ? [...builtins, { name: "lookup", description: "Lookup", promptSnippet: "custom lookup", promptGuidelines: ["use carefully"], inputSchema: { type: "object", properties: { action: { type: "string" } } } }] : opt.stub && opt.interrupt ? [{ name: "fixture", description: "", inputSchema: {} }] : builtins,
    endpoint, systemPrompt: "initial", volatilePrompt: "old", committedThrough: history.checkpoint.through,
    deadline: Date.now() + 45000, ...opt.override };
  let data = Buffer.alloc(0);
  const chunks: Buffer[] = [];
  let permits = 0;
  function respond(frame: Frame) {
    const { payload: p, type, requestId } = frame;
    assert.equal(frame.run, run);
    assert.equal(frame.seq, ++received);
    if (chunks.length) assert(["Pong", "Checkpoint"].includes(type));
    frames.push(frame);
    const ack = () => send("Ack", { seq: frame.seq, committedThrough: history.checkpoint.through }, requestId);
    switch (type) {
      case "Initialized": break;
      case "Ready": {
        const bytes = Buffer.from(JSON.stringify(history));
        const parts = Math.ceil(bytes.length / 524288);
        for (let part = 0; part < parts; part++) send("Checkpoint", {
          checkpointId: run, page: 0, lastPage: true, baseId: null, part, parts, through: history.checkpoint.through,
          totalBytes: bytes.length, digest: createHash("sha256").update(bytes).digest("hex"),
          data: bytes.subarray(part * 524288, (part + 1) * 524288).toString("base64") });
        send("StartRun", start);
        break;
      }
      case "ModelPermitRequest":
        send("ModelPermit", { invokeId: "invoke-" + ++permits, credential: "fixture-" + permits,
          expiresAt: Date.now() + 10000, systemPrompt: "new-system-" + permits, volatilePrompt: "volatile-" + permits }, requestId);
        break;
      case "Checkpoint": {
        assert.equal(p.part, chunks.length);
        assert.equal(p.baseId, base);
        chunks.push(Buffer.from(String(p.data), "base64"));
        if (chunks.length !== p.parts) break;
        const bytes = Buffer.concat(chunks.splice(0));
        assert.equal(createHash("sha256").update(bytes).digest("hex"), p.digest);
        const next = JSON.parse(bytes.toString()) as Snapshot;
        const all = history.events;
        for (const event of next.events) {
          assert.equal(event.parent_id, all.at(-1)?.event_id);
          assert.equal(event.seq, all.at(-1)!.seq + 1);
          all.push(event);
        }
        Object.assign(history, next, { events: all });
        base = String(p.checkpointId);
        ack();
        break;
      }
      case "ToolIntent":
        if (opt.interrupt) {
          send("ToolPending", { callId: (p.proposal as { callId: string }).callId, state: "approval" }, requestId);
          send("Cancel", { reason: "shutdown" });
          break;
        }
        assert(opt.liveTool);
        if (opt.steer) send("AddInput", opt.steer);
        send("ToolResult", { callId: (p.proposal as { callId: string }).callId, outcome: opt.unknown ? "unknown" : opt.interrupted ? "interrupted" : "succeeded",
          result: opt.large ? ["x".repeat(300000), "boundary"] : { ok: true }, media: [{ attachmentRef: "screen", mime: "image/png" }] }, requestId);
        break;
      case "ToolLookup":
        send("ToolResult", { callId: p.callId, outcome: "succeeded", result: { receipt: "found" },
          media: [{ attachmentRef: "screen", mime: "image/png" }] }, requestId);
        break;
      case "MediaRead":
        if (p.attachmentRef === "expired") {
          send("Failure", { code: "media_unavailable" }, requestId);
          break;
        }
        if (p.attachmentRef === "exact") {
          send("MediaChunk", { data: p.offset ? "" : Buffer.alloc(262144, 2).toString("base64"), offset: p.offset, eof: !!p.offset }, requestId);
          break;
        }
        assert.equal(p.attachmentRef, "screen");
        send("MediaChunk", { data: "iVBORw0KGgo=", offset: 0, eof: true }, requestId);
        break;
      case "HandoverContext":
        send("HandoverInfo", { gatheredAt: 42, notesSnapshot: {}, entryIndex: [], jobReports: [], workingNote: null }, requestId);
        break;
      case "Usage":
      case "HandoverDiscard": if (requestId) ack(); break;
      case "Compact":
        if (String(p.compactMode).startsWith("activate")) send("Activated", { summary: "activated", checkpoint: "cp" }, requestId);
        else ack();
        break;
      case "TextDelta": break;
      case "Finish": if (opt.late) send("AddInput", opt.late); ack(); break;
      case "Failure": assert.equal(p.code, opt.failure ?? (opt.unknown ? "unknown_effect" : undefined)); break;
      default: assert.fail("Unexpected " + type + " " + p.code);
    }
  }
  try {
    send("Hello", { sessionVersions: [1], major: 1, minor: 0, engine: "core", required: [], extensions: [], contentTypes: ["text","media","tool_request","tool_result"],
      tools: start.tools.map(t => t.name), contextTokens: start.contextWindow, maxFrameBytes: 1048576, compression: true, streaming: true });
    for await (const part of child.stdout) {
      data = Buffer.concat([data, part]);
      while (data.length >= 4 && data.length >= 4 + data.readUInt32BE()) {
        const end = 4 + data.readUInt32BE();
        respond(JSON.parse(data.subarray(4, end).toString()));
        data = data.subarray(end);
      }
    }
    const code = await closed;
    if (!opt.interrupt && !opt.unknown && !opt.failure) assert.equal(code, 0, "Frames: " + frames.map(f => f.type).join(","));
    assert.equal(frames.at(-1)?.type, opt.unknown || opt.failure ? "Failure" : opt.interrupt ? "ToolIntent" : "Finish");
    return frames;
  } finally {
    clearTimeout(timer);
    child.kill();
    await closed;
    await rm(home, { recursive: true, force: true });
  }
}

test("Pi -> substitute -> Pi with fresh homes, both pending tools resolved only by id", async t => {
  const fake = await mockModel(["call", "continued"]);
  t.after(fake.close);
  const history = fixture();
  const initial = input("first", 1);
  await attempt(history, fake.endpoint, [initial], { interrupt: true });
  assert.equal(history.checkpoint.pending_call_ids.length, 1);
  const supplement = { ...input("second", 2), delivery: "supplement" as const };
  const middle = await attempt(history, fake.endpoint, [initial, supplement], { stub: true, interrupt: true });
  assert.equal(middle.filter(f => f.type === "ToolLookup").length, 1);
  const last = await attempt(history, fake.endpoint, [initial, supplement, input("third", 3)]);
  assert.equal(last.filter(f => f.type === "ToolLookup").length, 1);
  assert.equal(last.filter(f => f.type === "ToolIntent").length, 0);
  assert.deepEqual(history.consumed_input_ids, ["first", "second", "third"]);
  assert.deepEqual(history.checkpoint.pending_call_ids, []);
  assert.equal(history.events.filter(e => e.kind === "tool_result").length, 2);
  for (const id of ["first", "second", "third"]) assert.equal(history.events.filter(e => e.event_id === id).length, 1);
  assert.equal(fake.requests.length, 2);
  const body = fake.requests[1].body;
  for (const token of ["prior summary", "[已遗忘]", "working", "first", "second", "third", "found", "iVBORw0KGgo="]) assert(body.includes(token), token);
  assert(!body.includes("covered history"));
});

test("new prompts and credential on every request, media, usage and UTF-16 progress", async t => {
  const fake = await mockModel(["call", "finished"]);
  t.after(fake.close);
  const history = fixture();
  const frames = await attempt(history, fake.endpoint, [input("first", 1)], { liveTool: true });
  assert.deepEqual(fake.requests.map(r => r.auth), ["Bearer fixture-1", "Bearer fixture-2"]);
  assert(fake.requests[1].body.includes("volatile-2") && fake.requests[1].body.includes("new-system-2"));
  assert(fake.requests[1].body.includes("iVBORw0KGgo="));
  assert.deepEqual(frames.filter(f => f.type === "Usage").map(f => f.payload.inputTokens), [15, 15]);
  assert.equal(history.progress_length, "working".length);
  const more = await attempt(history, fake.endpoint, [input("fourth", 4)], { stub: true });
  assert.deepEqual(more.at(-1)?.payload.output, [{ type: "text", text: "stub after finished" }]);
});

test("maintenance prepares incremental handover with compact permit and skips when no uncovered turns exist", async t => {
  const fake = await mockModel(["## Note\nKeep key context (entry:older-in)"]);
  t.after(fake.close);
  const history = withUncoveredTurns(fixture());
  // Put a second marker immediately before the retained turns, at the other end of the batch.
  const mid = history.events.findIndex(e => e.event_id === "mid-in");
  const next = history.events[mid];
  history.events.splice(mid, 0, { ...next, event_id: "replaced", kind: "redaction",
    payload: { reason: "replaced", event_ids: ["replaced"], privacy_epoch: 1 } });
  next.parent_id = "replaced";
  for (const entry of history.events.slice(mid + 1)) entry.seq++;
  history.checkpoint.through++;
  const eventCountBefore = history.events.length;
  const frames = await attempt(history, fake.endpoint, [], { maintain: true });
  assert.equal(frames.find(f => f.type === "ModelPermitRequest")?.payload.purpose, "compact");
  assert.equal(frames.find(f => f.type === "Usage")?.payload.status, "succeeded");
  const compact = frames.find(f => f.type === "Compact")?.payload;
  assert.equal(compact?.compactMode, "prepare");
  assert.equal(compact?.firstEntry, "older-in");
  assert.equal(compact?.lastEntry, "older-out");
  assert(Array.isArray(compact?.segments) && compact.segments.length === 1);
  assert.equal(compact.segments[0].firstEntry, "older-in");
  assert.equal(compact.segments[0].lastEntry, "older-out");
  assert.equal((frames.at(-1)?.payload.maintenanceOutcome as { status?: string } | undefined)?.status, "succeeded");
  assert.equal(history.events.length, eventCountBefore);

  // Without uncovered turns past the previous handover, maintenance skips remote compaction cleanly.
  const idleFrames = await attempt(fixture(), fake.endpoint, [], { maintain: true });
  assert(!idleFrames.some(f => f.type === "ModelPermitRequest"));
  assert.equal((idleFrames.at(-1)?.payload.maintenanceOutcome as { status?: string } | undefined)?.status, "not_needed");
});

test("steer arriving at Finish stays pending and is applied once on the next attempt", async t => {
  const fake = await mockModel(["one"]);
  t.after(fake.close);
  const history = fixture();
  const late = { ...input("late", 2), delivery: "steer" as const };
  const frames = await attempt(history, fake.endpoint, [input("first", 1)], { late });
  assert.deepEqual(frames.at(-1)?.payload.consumedInputIds, ["first"]);
  await attempt(history, fake.endpoint, [late, late], { stub: true });
  assert.deepEqual(history.consumed_input_ids, ["late"]);
  assert.equal(history.events.filter(e => e.event_id === "late").length, 1);
});

test("managed extension is dispatched through Core and steered while its tool is pending", async t => {
  const fake = await mockModel(["extension", "ok"]);
  t.after(fake.close);
  const history = fixture();
  const frames = await attempt(history, fake.endpoint, [input("first", 1)], {
    extension: true, liveTool: true, steer: { ...input("mid-turn", 2), delivery: "steer" },
  });
  assert.equal(frames.filter(f => f.type === "ToolIntent").length, 1);
  assert(fake.requests[0].body.includes("custom lookup") && fake.requests[0].body.includes("use carefully"));
  assert.equal(fake.requests[1].body.split("mid-turn").length, 2);
  assert.deepEqual(history.consumed_input_ids, ["first", "mid-turn"]);
});

test("unknown tool outcome cannot lead to a second model invocation", async t => {
  const fake = await mockModel(["call"]);
  t.after(fake.close);
  const history = fixture();
  const frames = await attempt(history, fake.endpoint, [input("first", 1)], { liveTool: true, unknown: true });
  assert.equal(fake.requests.length, 1);
  assert.equal(frames.filter(f => f.type === "Failure").length, 1);
  assert.equal(history.checkpoint.pending_call_ids.length, 1);
});

for (const scheme of ["x_api_key", "anthropic_oauth"] as const) {
  test("Anthropic " + scheme + " refreshes the request without losing the SDK identity", async t => {
    const fake = await mockModel(["anthropic answer"]);
    t.after(fake.close);
    await attempt(fixture(), fake.endpoint, [input("first", 1)], {
      override: { apiProtocol: "anthropic_messages", authScheme: scheme },
    });
    const { headers, body } = fake.requests[0];
    const oauth = scheme === "anthropic_oauth";
    assert.equal(headers.authorization, oauth ? "Bearer fixture-1" : undefined);
    assert.equal(headers["x-api-key"], oauth ? undefined : "fixture-1");
    assert.equal(body.includes("You are Claude Code"), oauth);
    if (oauth) {
      assert.equal(headers["x-app"], "cli");
      assert.match(String(headers["user-agent"]), /claude-cli/);
      assert.match(String(headers["anthropic-beta"]), /oauth-/);
    }
    assert(body.includes("new-system-1") && !body.includes("placeholder"));
  });
}

test("parallel computer requests keep original arguments and a multipart result checkpoint", async t => {
  const fake = await mockModel(["pair", "ok"]);
  t.after(fake.close);
  const history = fixture();
  const frames = await attempt(history, fake.endpoint, [input("first", 1)], { liveTool: true, large: true, override: { contextWindow: 2000000 } });
  const intents = frames.filter(f => f.type === "ToolIntent");
  assert.equal(intents.length, 2);
  for (const intent of intents) {
    const call = intent.payload.proposal as { name: string; arguments: object };
    assert.equal(call.name, "computer_use");
    assert.deepEqual(call.arguments, { deviceId: "fixture", operation: "tools" });
  }
  assert(frames.some(f => f.type === "Checkpoint" && Number(f.payload.parts) > 1));
  assert.equal(history.events.filter(e => e.kind === "tool_result").length, 2);
});

test("an interrupted device call can be explained but cannot be reissued on resume", async t => {
  const fake = await mockModel(["pc", "interrupted", "resume"]);
  t.after(fake.close);
  const history = fixture();
  await attempt(history, fake.endpoint, [input("first", 1)], { liveTool: true, interrupted: true });
  const frames = await attempt(history, fake.endpoint, [input("follow-up", 2)]);
  assert(!frames.some(f => f.type === "ToolLookup" || f.type === "ToolIntent"));
  assert(fake.requests.slice(1).every(r => r.body.includes("interrupted")));
});

test("overflow retry never commits the rejected empty assistant", async t => {
  const fake = await mockModel(["overflow", "ok"]);
  t.after(fake.close);
  const history = fixture();
  history.events.push({ ...history.events[0], event_id: "question", parent_id: "note", seq: 5,
    kind: "input", payload: { input_seq: 0, delivery: "prompt", request_hash: "hash0", content: [{ type: "text", text: "before" }] } });
  history.events.push({ ...history.events[0], event_id: "previous", parent_id: "question", seq: 6,
    kind: "assistant", payload: { content: [{ type: "text", text: "older response ".repeat(6000) }] } });
  history.checkpoint.through = 6;
  history.checkpoint.branch_head = "previous";
  const frames = await attempt(history, fake.endpoint, [input("first", 1)]);
  assert.deepEqual(frames.filter(f => f.type === "Usage").map(f => f.payload.status), ["failed", "succeeded"]);
  assert.equal(history.events.filter(e => e.kind === "assistant" && e.event_id !== "previous").length, 1);
});

test("only visible media are read, expired image is a marker and empty final chunk is valid", async t => {
  const fake = await mockModel(["ok"]);
  t.after(fake.close);
  const history = fixture();
  const old = history.events[1];
  assert(old.kind === "input");
  old.payload.content.push({ type: "media", attachmentRef: "invisible", mime: "image/png" });
  const fresh = input("first", 1);
  for (const attachmentRef of ["expired","exact"]) fresh.content.push({ type: "media", attachmentRef, mime: "image/png" });
  const frames = await attempt(history, fake.endpoint, [fresh]);
  assert.equal(frames.filter(f => f.type === "MediaRead").length, 3);
  assert(fake.requests[0].body.includes("[图片已过期]"));
});

test("foreground topic activates an existing summary or discards an invalid one", async t => {
  const fake = await mockModel(["active", "discard"]);
  t.after(fake.close);
  for (const valid of [true, false]) {
    const history = withUncoveredTurns(fixture());
    const frames = await attempt(history, fake.endpoint, [input("fresh", 4)], { override: {
      openingGap: { inputId: "fresh", gapMs: 1, topic: true },
      preparedHandover: { branchHead: history.checkpoint.branch_head, historyThrough: history.checkpoint.through, privacyEpoch: 1,
        firstEntry: "older-in", lastEntry: valid ? "recent-out" : "gone", startedAt: 2000, endedAt: 2000, body: "summary", createdAt: 3000 },
    } });
    if (valid) assert(frames.some(f => f.type === "Compact" && f.payload.compactMode === "activate_prepared"));
    else assert(frames.some(f => f.type === "HandoverDiscard"));
  }
});

test("maintenance advertises custom guidelines and reports classified summary failure", async t => {
  const fake = await mockModel(["missing heading"]);
  t.after(fake.close);
  const frames = await attempt(withUncoveredTurns(fixture()), fake.endpoint, [], { maintain: true, extension: true });
  assert(fake.requests[0].body.includes("custom lookup") && fake.requests[0].body.includes("use carefully"));
  const failure = frames.find(f => f.type === "Compact" && f.payload.compactMode === "record_failure");
  assert.equal(failure?.payload.failure, "invalid_summary");
  assert(!failure?.payload.text);
  assert.equal((frames.at(-1)?.payload.maintenanceOutcome as { status?: string } | undefined)?.status, "retryable_failure");
});

test("HTTP failures produce safe categories", async t => {
  const fake = await mockModel(["status-401","status-404","status-429","status-503"]);
  t.after(fake.close);
  for (const failure of ["auth_failed","endpoint_not_found","rate_limited","service_busy"]) {
    const frames = await attempt(fixture(), fake.endpoint, [input("fresh",1)], { failure });
    assert.deepEqual(frames.at(-1)?.payload, { code: failure });
  }
});

test("foreground explicit topic without prepared handover answers directly without waiting on remote compaction", async t => {
  const fake = await mockModel(["answer"]);
  t.after(fake.close);
  const history = fixture();
  history.events.push({ ...history.events[0], event_id: "older", parent_id: "note", seq: 5, kind: "input",
    payload: { input_seq: 1, request_hash: "old", delivery: "prompt", content: [{ type: "text", text: "earlier context ".repeat(5000) }] } });
  history.checkpoint.through = 5;
  history.checkpoint.branch_head = "older";
  const frames = await attempt(history, fake.endpoint, [input("new", 2)], { override: { openingGap: { inputId: "new", gapMs: 0, topic: true } } });
  assert(!frames.some(f => f.type === "Compact"));
  assert.deepEqual(frames.filter(f => f.type === "Usage").map(f => f.payload.purpose), ["answer"]);
  assert.equal(history.events.filter(e => e.kind === "handover").length, 1);
});

test("foreground emergency overflow triggers single bounded compaction before answering", async t => {
  const fake = await mockModel(["## Emergency\nPreserve prior constraint (entry:older-in)", "answer"]);
  t.after(fake.close);
  // The older turn (~14k tokens) fits one emergency batch.
  // The current input (~40k) keeps us above the hard limit even after folding replies.
  const history = withUncoveredTurns(fixture(), 1400);
  const current = input("new", 4);
  current.content = [{ type: "text", text: "current request ".repeat(7500) }];
  const frames = await attempt(history, fake.endpoint, [current], {
    override: { contextWindow: 65536, maxOutputTokens: 16384 },
  });
  const compact = frames.find(f => f.type === "Compact" && f.payload.compactMode === "activate");
  assert(compact, "overflow past hard limit should run single bounded emergency compaction");
  assert.equal(compact.payload.decisionReason, "hard_limit");
  assert.equal(compact.payload.lastEntry, "older-out");
  assert.deepEqual(frames.filter(f => f.type === "Usage").map(f => f.payload.purpose), ["compact", "answer"]);
  assert.equal(history.events.filter(e => e.kind === "handover").length, 2);
});

test("foreground emergency compaction skips a redaction prefix before the oversized first turn", async t => {
  const fake = await mockModel(["## Emergency\nKeep the first turn (entry:older-in)", "answer"]);
  t.after(fake.close);
  const history = withUncoveredTurns(fixture(), 6000);
  const frames = await attempt(history, fake.endpoint, [input("new", 4)], {
    override: { contextWindow: 32768, maxOutputTokens: 1024 },
  });
  assert.deepEqual(frames.find(f => f.type === "HandoverContext")?.payload.coveredIds, ["older-in", "older-out"]);
  const compact = frames.find(f => f.type === "Compact" && f.payload.compactMode === "activate");
  assert.equal(compact?.payload.firstEntry, "older-in");
  assert.equal(compact?.payload.lastEntry, "older-out");
  assert.deepEqual(frames.filter(f => f.type === "Usage").map(f => f.payload.purpose), ["compact", "answer"]);
  assert(fake.requests[1].body.includes("second turn question") && fake.requests[1].body.includes("recent question"));
});

test("foreground emergency compaction reports a local budget failure before requesting a model", async t => {
  const fake = await mockModel([]);
  t.after(fake.close);
  const history = withUncoveredTurns(fixture(), 2200);
  const frames = await attempt(history, fake.endpoint, [input("new", 4)], {
    override: { contextWindow: 12000, maxOutputTokens: 1024 },
    failure: "compaction_failed",
  });
  assert.equal(frames.find(f => f.type === "Compact" && f.payload.compactMode === "record_failure")?.payload.failure, "context_overflow");
  assert(!frames.some(f => f.type === "ModelPermitRequest"));
  assert.equal(fake.requests.length, 0);
  assert.equal(history.events.filter(e => e.kind === "handover").length, 1);
});

test("deleted keep point, legacy notice and adjacent text and tool proposal survive restoration", async t => {
  const fake = await mockModel(["continued"]);
  t.after(fake.close);
  const history = fixture();
  const masked = history.events[3];
  assert(masked.kind === "redaction");
  masked.payload.reason = "deleted";
  const base = history.events[0];
  history.events.push({ ...base, event_id: "notice", parent_id: "note", seq: 5, kind: "notice",
    source_ref: "message:original", payload: { role:"system",content: [{ type: "text", text: "system notice" }] } },
    { ...base, event_id: "answer", parent_id: "notice", seq: 6, kind: "assistant",
      payload: { content: [{ type: "text", text: "going to look" }] } },
    { ...base, event_id: "req", parent_id: "answer", seq: 7, kind: "tool_request",
      payload: { name: "broker", arguments: {}, callId: "stable", providerId: "tool" } },
    { ...base, event_id: "res", parent_id: "req", seq: 8, kind: "tool_result",
      payload: { outcome: "succeeded", result: { hidden: "original output" }, media: [{ attachmentRef: "never-read", mime: "image/png" }], callId: "stable" } },
    { ...base, event_id: "extract", parent_id: "res", seq: 9, kind: "excerpt",
      payload: { target_id: "res", content: [{ type: "text", text: "short output" }] } });
  history.checkpoint.through = 9;
  history.checkpoint.branch_head = "extract";
  await attempt(history, fake.endpoint, [input("question", 1)]);
  const body = fake.requests[0].body;
  assert(body.includes("message:original") && body.includes("system notice"));
  assert(body.includes("short output") && !body.includes("original output"));
  const assistant = JSON.parse(body).messages.filter((m: {role: string}) => m.role === "assistant");
  assert.equal(assistant.length, 1);
  assert.equal(assistant[0].content, "going to look");
  assert.equal(assistant[0].tool_calls.length, 1);
});

test("source_ref never converts an active input or an assistant into quoted history", async t => {
  const fake = await mockModel(["done"]);
  t.after(fake.close);
  const history = fixture();
  const base = history.events[0];
  history.events.push(
    { ...base, seq: 5, event_id: "normal-answer", parent_id: "note", source_ref: "message:m2",
      kind: "assistant", payload: { content: [{ type: "text", text: "normal assistant" }] } },
    { ...base, seq: 6, event_id: "replay", parent_id: "normal-answer", source_ref: "message:m1",
      kind: "input", payload: { input_seq: 9, request_hash: "hash-9", delivery: "prompt", content: [{ type: "text", text: "replay" }] } });
  history.checkpoint.through = 6;
  history.checkpoint.branch_head = "replay";
  await attempt(history, fake.endpoint, [input("replay", 9)]);
  const messages = JSON.parse(fake.requests[0].body).messages as { role: string; content: unknown }[];
  assert(messages.some(m => m.role === "assistant" && m.content === "normal assistant"));
  assert.equal(messages.filter(m => m.role === "user" && JSON.stringify(m.content).includes("replay")).length, 1);
  assert.deepEqual(history.consumed_input_ids, ["replay"]);
  assert.equal(history.events.filter(e => e.event_id === "replay").length, 1);
});

test("standalone withdrawal following a range summary cannot swallow retained turns", async t => {
  const fake = await mockModel(["ok"]);
  t.after(fake.close);
  const history = fixture();
  const base = history.events[0];
  history.events.splice(2, 3,
    { ...base, seq: 2, parent_id: "old", event_id: "withdraw", kind: "redaction",
      payload: { reason: "forgotten", event_ids: ["elsewhere"], privacy_epoch: 1 } },
    { ...base, seq: 3, parent_id: "withdraw", event_id: "kept", kind: "assistant",
      payload: { content: [{ type: "text", text: "visible answer" }] } },
    { ...base, seq: 4, parent_id: "kept", event_id: "note", kind: "summary",
      payload: { from: 1, through: 1, content: [{ type: "text", text: "range summary" }] } });
  await attempt(history, fake.endpoint, [input("fresh", 2)]);
  assert(fake.requests[0].body.includes("visible answer"));
  assert(fake.requests[0].body.includes("range summary"));
  assert(!fake.requests[0].body.includes("covered history"));
});

function trimmed(history = fixture()): Snapshot {
  history.events.splice(0, 3);
  const note = history.events[1];
  assert(note.kind === "handover");
  delete note.payload.episode;
  history.anchor = { parent_id: "fork", parent_seq: 2, first_id: "masked", summary_id: "note", summary_seq: 4,
    through: history.checkpoint.through, privacy_epoch: 1, branch_id: "alt" };
  return history;
}

test("cropped source bounds preserve legacy backoff, segmented preparation and activation across an anchor", async t => {
  const fake = await mockModel(["## Note\nKeep across anchor (entry:older-in)", "answer"]);
  t.after(fake.close);
  // Historical compatibility: legacy callers without `compactionState` still honor `blockedRanges`.
  const blocked = await attempt(trimmed(withUncoveredTurns(fixture())), fake.endpoint, [], { maintain: true, override: {
    blockedRanges: [{ firstEntry: "old", lastEntry: "older-out" }],
  } });
  assert(!blocked.some(f => f.type === "ModelPermitRequest"));
  const prepared = await attempt(trimmed(withUncoveredTurns(fixture())), fake.endpoint, [], { maintain: true });
  const p = prepared.find(f => f.type === "Compact")?.payload;
  assert.equal(p?.compactMode, "prepare");
  assert.equal(p?.firstEntry, "old");
  assert.equal(p?.lastEntry, "older-out");
  assert.equal(p?.startedAt, 1000);
  assert.equal(p?.endedAt, 2000);
  assert.equal(p?.branchHead, undefined);
  assert.equal(p?.historyThrough, undefined);
  assert.equal(p?.privacyEpoch, undefined);
  assert(Array.isArray(p?.segments) && p.segments.length >= 2);
  assert.equal(p.segments[0].firstEntry, "old");
  assert.equal(p.segments.at(-1).firstEntry, "older-in");
  assert.equal(p.segments.at(-1).lastEntry, "older-out");
  // Historical compatibility: legacy single-body prepared handover still activates across an anchor.
  const next = trimmed(withUncoveredTurns(fixture()));
  const frames = await attempt(next, fake.endpoint, [input("fresh", 4)], { override: {
    preparedHandover: { branchHead: next.checkpoint.branch_head, firstEntry: "old", lastEntry: "older-out",
      historyThrough: next.checkpoint.through, privacyEpoch: 1, startedAt: 1000, endedAt: 2000, createdAt: 5000, body: "saved" },
    openingGap: { topic: true, inputId: "fresh", gapMs: 1 },
  } });
  assert(frames.some(f => f.type === "Compact" && f.payload.compactMode === "activate_prepared"));
  const handover = next.events.findLast(e => e.kind === "handover");
  assert(handover?.kind === "handover" && handover.event_id !== "note");
  assert.equal(handover.payload.source_first_id, "old");
  assert.equal(handover.payload.source_last_id, "older-out");
  assert.equal(handover.payload.source_first_ms, 1000);
  assert.equal(handover.payload.history_through, undefined);
});

test("paging an image excerpt preserves the original structured tool text without reading media", async t => {
  const fake = await mockModel(["ok"]);
  t.after(fake.close);
  const history = fixture();
  const base = history.events[0];
  const large = "original-detail ".repeat(16000);
  history.events.push(
    { ...base, seq: 5, event_id: "request", parent_id: "note", kind: "tool_request",
      payload: { name: "broker", arguments: {}, callId: "tool", providerId: "source" } },
    { ...base, seq: 6, event_id: "result", parent_id: "request", kind: "tool_result",
      payload: { callId: "tool", outcome: "succeeded", result: { field: "preserved-field", detail: large },
        media: [{ attachmentRef: "must-not-fetch", mime: "image/png" }] } },
    { ...base, seq: 7, event_id: "excerpt", parent_id: "result", kind: "excerpt",
      payload: { target_id: "result", content: [{ type: "text", text: large + "[图片]" }] } });
  history.checkpoint.through = 7;
  history.checkpoint.branch_head = "excerpt";
  const frames = await attempt(history, fake.endpoint, [input("read-more", 4)], { override: { contextWindow: 32768 } });
  assert(!frames.some(f => f.type === "MediaRead"));
  assert(history.events.some(e => e.kind === "excerpt" && e.event_id !== "excerpt" &&
    JSON.stringify(e.payload.content).includes("preserved-field")));
});


test("only an adjacent standalone request merges and later references use its surviving ID", async () => {
  const history = fixture();
  const base = history.events[0];
  history.events.push(
    { ...base, seq: 5, event_id: "a", parent_id: "note", kind: "assistant", payload: { content: [{ type: "text", text: "first" }] } },
    { ...base, seq: 6, event_id: "deleted", parent_id: "a", kind: "redaction", payload: { event_ids: ["deleted"], reason: "deleted", privacy_epoch: 1 } },
    { ...base, seq: 7, event_id: "b", parent_id: "deleted", kind: "assistant", payload: { content: [{ type: "text", text: "second" }] } },
    { ...base, seq: 8, event_id: "call", parent_id: "b", kind: "tool_request", payload: { name: "lookup", callId: "k", providerId: "p", arguments: {} } },
    { ...base, seq: 9, event_id: "result", parent_id: "call", kind: "tool_result", payload: { callId: "k", result: {}, media: [], outcome: "succeeded" } },
    { ...base, seq: 10, event_id: "alias", parent_id: "result", kind: "excerpt", payload: { target_id: "call", content: [{ type: "text", text: "later" }] } });
  history.checkpoint.through = 10;
  history.checkpoint.branch_head = "alias";
  const start: Start = { mode: "answer", conversationId: "c", taskId: "task", taskInputIds: [], inputs: [], tools: [],
    policyRef: "fixture", deadline: Date.now() + 60000, committedThrough: 10, provider: "openai", apiProtocol: "openai_completions",
    authScheme: "bearer", endpoint: "http://127.0.0.1:1", model: "mock", contextWindow: 10000, maxOutputTokens: 512,
    systemPrompt: "", volatilePrompt: "", blockedRanges: [] };
  const bridge = new Bridge(new Pipe(), start, history);
  await bridge.load(start);
  const entries = bridge.config.entries;
  assert.deepEqual(entries.filter(e => e.type === "message" && e.message.role === "assistant").map(e => e.id), ["a", "b"]);
  const alias = entries.find(e => e.id === "alias");
  assert(alias?.type === "context_edit" && alias.targetId === "b");

  // An uncut import may retain an older compaction inside the newest
  // one's tail. Its first retained request now lives in assistant "b".
  history.events.push(
    { ...base, seq: 11, event_id: "older", parent_id: "alias", kind: "summary",
      payload: { from: 5, through: 7, content: [{ type: "text", text: "summary" }] } },
    { ...base, seq: 12, event_id: "latest", parent_id: "older", kind: "summary",
      payload: { from: 1, through: 6, content: [{ type: "text", text: "latest" }] } });
  history.checkpoint.through = start.committedThrough = 12;
  history.checkpoint.branch_head = history.checkpoint.summary_id = "latest";
  const imported = new Bridge(new Pipe(), start, history);
  await imported.load(start);
  const older = imported.config.entries.find(e => e.id === "older");
  assert(older?.type === "compaction" && older.firstKeptEntryId === "b");
});
