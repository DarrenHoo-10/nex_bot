import test from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createHash, randomUUID } from "node:crypto";
import type { Entry, Frame, Input, Snapshot, Start } from "../protocol.ts";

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
      payload: { from: 1, through: 1, summary: "prior summary", checkpoint: "x", keep_from: "masked", episode: "episode" } },
  ];
  return { events, applied_input_ids: [], consumed_input_ids: [], progress_length: 0,
    checkpoint: { through: 4, branch_head: "note", branch_id: "alt", summary_id: "note", model: "mock", privacy_epoch: 1,
      conversation_id: "c", pending_call_ids: [], pending_input_ids: [] } };
}

async function mockModel(replies: string[]) {
  const requests: { body: string; auth?: string }[] = [];
  const server = createServer(async (req, res) => {
    const body = [];
    for await (const bytes of req) body.push(bytes);
    requests.push({ body: Buffer.concat(body).toString(), auth: req.headers.authorization });
    const answer = replies.shift();
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    const chunk = (delta: unknown, finish_reason: string | null) => {
      const data = { id: "model-1", object: "chat.completion.chunk", created: 123, model: "mock",
        choices: [{ index: 0, delta, finish_reason }], ...(finish_reason && { usage: { prompt_tokens: 15, completion_tokens: 6, total_tokens: 21 } }) };
      res.write("data: " + JSON.stringify(data) + "\n\n");
    };
    if (answer === "call" || answer === "extension") {
      chunk({ role: "assistant", content: "working", tool_calls: [{ index: 0, id: "tool1", type: "function",
        function: { name: answer === "extension" ? "lookup" : "broker", arguments: JSON.stringify({ action: "tool.search" }) } }] }, null);
      chunk({}, "tool_calls");
    } else {
      chunk({ role: "assistant", content: answer }, null);
      chunk({}, "stop");
    }
    res.end("data: [DONE]\n\n");
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address();
  assert(addr && typeof addr !== "string");
  return { requests, endpoint: "http://127.0.0.1:" + addr.port + "/v1", close: () => server.close() };
}

type Options = { stub?: boolean; interrupt?: boolean; late?: Input; maintain?: boolean; liveTool?: boolean; extension?: boolean; unknown?: boolean; steer?: Input };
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
    inputs, taskInputIds: [...ids], contextWindow: 128000, maxOutputTokens: 4096, policyRef: "local",
    tools: opt.extension ? [{ name: "lookup", description: "Lookup", inputSchema: { type: "object", properties: { action: { type: "string" } } } }] : opt.stub && opt.interrupt ? [{ name: "fixture", description: "", inputSchema: {} }] : [],
    endpoint, systemPrompt: "initial", volatilePrompt: "old", committedThrough: history.checkpoint.through,
    deadline: Date.now() + 45000 };
  let data = Buffer.alloc(0);
  const chunks: Buffer[] = [];
  let permits = 0;
  function respond(frame: Frame) {
    const { payload: p, type, requestId } = frame;
    assert.equal(frame.run, run);
    assert.equal(frame.seq, ++received);
    frames.push(frame);
    const ack = () => send("Ack", { seq: frame.seq, committedThrough: history.checkpoint.through }, requestId);
    switch (type) {
      case "Ready": {
        const bytes = Buffer.from(JSON.stringify(history));
        const parts = Math.ceil(bytes.length / 524288);
        for (let part = 0; part < parts; part++) send("Checkpoint", {
          checkpointId: run, baseId: null, part, parts, through: history.checkpoint.through,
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
      case "ExtensionToolTrace": break;
      case "ToolIntent":
        if (opt.interrupt) {
          send("ToolPending", { callId: (p.proposal as { callId: string }).callId, state: "approval" }, requestId);
          send("Cancel", { reason: "shutdown" });
          break;
        }
        assert(opt.liveTool);
        if (opt.steer) send("AddInput", opt.steer);
        send("ToolResult", { callId: (p.proposal as { callId: string }).callId, outcome: opt.unknown ? "unknown" : "succeeded",
          result: { ok: true }, media: [{ attachmentRef: "screen", mime: "image/png" }] }, requestId);
        break;
      case "ToolLookup":
        send("ToolResult", { callId: p.callId, outcome: "succeeded", result: { receipt: "found" },
          media: [{ attachmentRef: "screen", mime: "image/png" }] }, requestId);
        break;
      case "MediaRead":
        assert.equal(p.attachmentRef, "screen");
        send("MediaChunk", { data: "iVBORw0KGgo=", offset: 0, eof: true }, requestId);
        break;
      case "HandoverContext":
        send("HandoverInfo", { gatheredAt: 42, notesSnapshot: {}, entryIndex: [], jobReports: [], workingNote: null }, requestId);
        break;
      case "Usage":
      case "Compact": if (requestId) ack(); break;
      case "TextDelta": break;
      case "Finish": if (opt.late) send("AddInput", opt.late); ack(); break;
      case "Failure": assert(opt.unknown && p.code === "unknown_effect"); break;
      default: assert.fail("Unexpected " + type + " " + p.code);
    }
  }
  try {
    send("Hello", { major: 1, minor: 0, engine: "core", required: [], extensions: [], contentTypes: ["text","media","tool_request","tool_result"],
      tools: [], contextTokens: 128000, maxFrameBytes: 1048576, compression: true, streaming: true });
    for await (const part of child.stdout) {
      data = Buffer.concat([data, part]);
      while (data.length >= 4 && data.length >= 4 + data.readUInt32BE()) {
        const end = 4 + data.readUInt32BE();
        respond(JSON.parse(data.subarray(4, end).toString()));
        data = data.subarray(end);
      }
    }
    const code = await closed;
    if (!opt.interrupt && !opt.unknown) assert.equal(code, 0, "Frames: " + frames.map(f => f.type).join(","));
    assert.equal(frames.at(-1)?.type, opt.unknown ? "Failure" : opt.interrupt ? "ToolIntent" : "Finish");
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

test("maintenance prepares handover with compact permit and no task or tool", async t => {
  const fake = await mockModel(["## Note\nKeep"]);
  t.after(fake.close);
  const history = fixture();
  const frames = await attempt(history, fake.endpoint, [], { maintain: true });
  assert.equal(frames.find(f => f.type === "ModelPermitRequest")?.payload.purpose, "compact");
  assert.equal(frames.find(f => f.type === "Usage")?.payload.status, "succeeded");
  assert.equal(frames.find(f => f.type === "Compact")?.payload.compactMode, "prepare");
  assert.equal(history.events.length, 5);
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

test("managed extension is audited and steered while its tool is pending", async t => {
  const fake = await mockModel(["extension", "ok"]);
  t.after(fake.close);
  const history = fixture();
  const frames = await attempt(history, fake.endpoint, [input("first", 1)], {
    extension: true, liveTool: true, steer: { ...input("mid-turn", 2), delivery: "steer" },
  });
  const traces = frames.filter(f => f.type === "ExtensionToolTrace");
  assert.deepEqual(traces.map(f => f.payload.phase), ["start", "end"]);
  assert.equal(frames.filter(f => f.type === "ToolIntent").length, 1);
  assert.equal((traces[0].payload.proposal as { callId: string }).callId, (traces[1].payload.result as { callId: string }).callId);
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
