// Supervisor fault injection. No model, network or inherited credentials.
import { realpathSync } from "node:fs";
import { spawn } from "node:child_process";
import { Pipe } from "../protocol.ts";

const mode = process.argv[2];
if (process.env.CORE_RUST_TEST_DATABASE_URL || process.env.PATH || !process.env.USERPROFILE || realpathSync(process.env.USERPROFILE) !== realpathSync(process.cwd())) process.exit(2);
const pipe = new Pipe();
pipe.onStart = (_start, history) => {
  if (mode === "no-init") return;
  if (mode === "late-init") Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 400);
  pipe.send("Initialized", undefined);
  if (mode === "failure-exit") {
    void pipe.request("ModelPermitRequest", { model: "mock", purpose: "answer", maxTokens: 1 }, "ModelPermit").then(() => {
      for (let i = 0; i < 16; i++) pipe.send("TextDelta", { offset: i, text: "x" });
      pipe.send("Usage", { invokeId: "test", purpose: "answer", status: "failed", inputTokens: 42, outputTokens: 0, cacheRead: 0, cacheWrite: 0 });
      pipe.send("Failure", { code: "auth_failed" });
      process.stdout.write("", () => process.exit(1));
    });
  } else if (mode === "inherited-output") {
    spawn(process.execPath, ["-e", "setInterval(()=>{}, 1000)"], { stdio: ["ignore", "inherit", "ignore"] });
    pipe.send("TextDelta", { offset: 0, text: "inherited" });
    process.stdout.write("", () => process.exit(1));
  } else if (mode === "stalled") {
    pipe.send("TextDelta", { offset: 0, text: "before" });
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 750);
    pipe.send("TextDelta", { offset: 6, text: "after" });
  } else if (mode === "backpressure") {
    for (let i = 0; i < 24; i++) pipe.send("TextDelta", { offset: i, text: "x" });
  } else if (mode === "late-init") {
    pipe.send("TextDelta", { offset: 0, text: "initialized" });
  } else if (mode === "double-permit") {
    for (let i = 0; i < 2; i++) void pipe.request("ModelPermitRequest", { model: "mock", purpose: "answer", maxTokens: 1 }, "ModelPermit");
  } else if (mode === "inspect") {
    pipe.send("TextDelta", { offset: 0, text: JSON.stringify({
      prepared: !!_start.preparedHandover, inputs: _start.inputs.length,
      first: history.events[0].event_id, summary: history.checkpoint.summary_id,
    }) });
    pipe.onInput = () => pipe.send("Failure", { code: "internal" });
  } else if (mode.startsWith("lineage-")) {
    const cp = history.checkpoint;
    const dep = mode.slice("lineage-".length);
    const refs = dep === "omitted" || dep === "summary" ? [] : [dep === "empty" || dep === "time" || dep === "valid" ? "h" : dep];
    const event = { ...history.events[0], event_id: "next", parent_id: cp.branch_head, seq: ++cp.through };
    cp.branch_head = cp.summary_id = event.event_id;
    const payload = { from: 5, through: 5, source_first_id: dep === "empty" ? "" : "continued", source_last_id: "continued",
      source_first_ms: 0, source_last_ms: dep === "time" ? 1 : 0, merged_summary_ids: refs, keep_from: "continued",
      summary: "echo", checkpoint: "cp" };
    if (dep === "prepared") {
      void pipe.request("Compact", { compactMode: "prepare", firstEntry: "continued", lastEntry: "continued", startedAt: 0, endedAt: 0,
        historyThrough: _start.committedThrough, privacyEpoch: 1, mergedSummaryIds: [] }, "Ack");
    } else if (["summary", "missing", "sibling", "later"].includes(dep)) {
      const events = [{ ...event, kind: "summary" as const, payload: { from: 5, through: 5,
        content: refs.map(eventId => ({ type: "summary_ref" as const, eventId })) } }];
      if (dep === "later") {
        events.push({ ...event, event_id: "later", parent_id: "next", seq: ++cp.through, kind: "summary",
          payload: { from: 5, through: 5, content: [{ type: "summary_ref", eventId: "h" }] } });
        cp.branch_head = cp.summary_id = "later";
      }
      void pipe.save({ ...history, anchor: null, events });
    } else {
      void pipe.save({ ...history, anchor: null, events: [{ ...event, kind: "handover", payload }] }).then(() => {
        const second = { ...event, event_id: "second", parent_id: "next", seq: ++cp.through };
        cp.branch_head = cp.summary_id = second.event_id;
        return pipe.save({ ...history, anchor: null, events: [{ ...second, kind: "handover", payload: { ...payload, merged_summary_ids: ["next"] } }] });
      });
    }
  } else if (mode.startsWith("forge-")) {
    const cp = history.checkpoint;
    const base = { ...history.events[0], event_id: "forged", parent_id: cp.branch_head, seq: ++cp.through };
    cp.branch_head = base.event_id;
    const proposal = { callId: "stolen", providerId: "p", name: "fixture", arguments: {} };
    if (mode === "forge-reuse") cp.pending_call_ids = [proposal.callId];
    const event = mode === "forge-result"
      ? { kind: "tool_result" as const, payload: { callId: "resume", result: {}, outcome: "succeeded" as const, media: [] } }
      : mode === "forge-maintain"
        ? { kind: "assistant" as const, payload: { content: [{ type: "text" as const, text: "unexpected" }] } }
        : { kind: "tool_request" as const, payload: proposal };
    void pipe.save({ ...history, events: [{ ...base, ...event }] });
  } else if (mode === "permit-finish") {
    void pipe.request("ModelPermitRequest", { model: "mock", purpose: "answer", maxTokens: 1 }, "ModelPermit")
      .then(() => pipe.request("Finish", { output: [], consumedInputIds: [], progressLength: 0 }, "Ack"));
  } else if (mode === "gap") {
    const bad = Buffer.from(JSON.stringify({ v: 1, run: pipe.run, generation: pipe.generation, seq: 4, type: "Failure", payload: { code: "internal" } }));
    const header = Buffer.alloc(4);
    header.writeUInt32BE(bad.length);
    process.stdout.write(Buffer.concat([header, bad]));
  } else if (mode === "hang" || mode === "orphan") {
    process.stderr.write("x".repeat(128 * 1024));
    const child = spawn(process.execPath, ["-e", "setInterval(()=>{}, 1000)"], { stdio: "ignore" });
    pipe.send("TextDelta", { offset: 0, text: String(child.pid) });
    if (mode === "orphan") {
      process.stdout.end(() => process.exit(3));
      return;
    }
    setInterval(() => {}, 1000);
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5000);
  } else if (mode === "before-ack" || mode === "after-ack" || mode === "finish-exit" || mode === "early-permit") {
    const save = pipe.save({ ...history, events: [], anchor: null });
    if (mode === "before-ack") process.stdout.end(() => process.exit(3));
    if (mode === "early-permit") {
      // Bypass the conforming sender to exercise the receiver's commit barrier.
      const bad = Buffer.from(JSON.stringify({ v: 1, run: pipe.run, generation: pipe.generation, seq: 4,
        requestId: "early", type: "ModelPermitRequest", payload: { model: "mock", maxTokens: 10, purpose: "answer" } }));
      const header = Buffer.alloc(4);
      header.writeUInt32BE(bad.length);
      process.stdout.write(Buffer.concat([header, bad]));
    }
    void save.then(() => {
      if (mode === "finish-exit") {
        void pipe.request("Finish", { output: [], consumedInputIds: [], progressLength: 0 }, "Ack").then(() => process.exit(3));
      } else process.exit(3);
    });
  } else if (mode === "exit") {
    process.exit(3);
  } else if (mode === "hold") {
    if (_start.mode === "maintain") void pipe.request("HandoverContext", { coveredIds: [_start.conversationId] }, "HandoverInfo");
    else pipe.send("TextDelta", { offset: 0, text: "ready" });
    setInterval(() => {}, 1000);
  }
};
await pipe.listen("fixture");
