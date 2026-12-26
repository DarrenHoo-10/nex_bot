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
  if (mode === "stalled") {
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
