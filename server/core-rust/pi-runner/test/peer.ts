// Supervisor fault injection. No model, network or inherited credentials.
import { realpathSync } from "node:fs";
import { spawn } from "node:child_process";
import { Pipe } from "../protocol.ts";

const mode = process.argv[2];
if (process.env.CORE_RUST_TEST_DATABASE_URL || process.env.PATH || !process.env.USERPROFILE || realpathSync(process.env.USERPROFILE) !== realpathSync(process.cwd())) process.exit(2);
const pipe = new Pipe();
pipe.onStart = (_start, history) => {
  if (mode === "no-init") return;
  if (mode === "init-failure") {
    process.stdin.once("close", () => {
      void pipe.request("MediaRead", { attachmentRef: "item", offset: 0, limit: 16 }, "MediaChunk");
      setTimeout(() => {
        pipe.send("Failure", { code: "auth_failed" });
        process.stdout.write("", () => process.exit(1));
      }, 150);
    });
    process.stdin.destroy(new Error("fixture"));
    return;
  }
  if (mode === "late-init") Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 400);
  pipe.send("Initialized", undefined);
  if (mode === "failure-exit") {
    void pipe.request("ModelPermitRequest", { model: "mock", purpose: "answer", maxTokens: 1 }, "ModelPermit").then(() => {
      for (let i = 0; i < 16; i++) pipe.send("TextDelta", { offset: i, text: "x" });
      pipe.send("Usage", { invokeId: "test", purpose: "answer", status: "failed", inputTokens: 42, outputTokens: 0, cacheRead: 0, cacheWrite: 0 });
      pipe.send("Failure", { code: "auth_failed" });
      process.stdout.write("", () => process.exit(1));
    });
  } else if (mode.startsWith("inherited-")) {
    // Windows needs a separately started process and an explicitly inherited
    // fd. On Unix keep the grandchild in the supervised process group.
    const script = mode === "inherited-trickle"
      ? "process.stdout.on('error',()=>process.exit(1));setInterval(()=>process.stdout.write(' '),80);setTimeout(()=>process.exit(),12000)"
      : "setTimeout(()=>{},12000)";
    const holder = spawn(process.execPath, ["-e", script], {
      detached: process.platform === "win32", stdio: ["ignore", 1, "ignore"], windowsHide: true,
    });
    holder.on("spawn", () => {
      pipe.send("TextDelta", { offset: 0, text: "inherited" });
      if (mode === "inherited-prefix") process.stdout.write(Buffer.from([0, 0]));
      if (mode === "inherited-half") process.stdout.write(Buffer.from([0, 0, 0, 8, 123, 34, 118, 34]));
      if (mode === "inherited-trickle") process.stdout.write(Buffer.from([0, 0, 32, 0]));
      process.stdout.write("", () => process.exit(1));
    });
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
  } else if (mode.startsWith("water-")) {
    const cp = history.checkpoint;
    const scenario = mode.slice(6);
    const make = (id: string) => {
      const event = { ...history.events[0], event_id: id, parent_id: cp.branch_head, seq: ++cp.through };
      cp.branch_head = cp.summary_id = id;
      const payload = { from: 5, through: 5, source_first_id: "continued", source_last_id: "continued",
        source_first_ms: 0, source_last_ms: 0, keep_from: "continued", history_through: 999999,
        summary: "echo", checkpoint: "cp" };
      if (scenario === "hidden") payload.keep_from = "old-delete";
      if (scenario === "time") payload.source_last_ms = 1;
      if (scenario === "unknown") payload.source_first_id = "missing";
      if (scenario === "sibling") { payload.source_last_id = "sibling"; payload.through = 6; }
      return { ...event, kind: "handover" as const, payload };
    };
    if (scenario === "excerpt" || scenario === "tombstone" || scenario === "cut") {
      const event = { ...history.events[0], event_id: "new-excerpt", parent_id: cp.branch_head, seq: ++cp.through };
      cp.branch_head = event.event_id;
      const target_id = scenario === "tombstone" ? "keep" : scenario === "cut" ? "i" : "continued";
      void pipe.save({ ...history, anchor: null, events: [{ ...event, kind: "excerpt", payload: {
        history_through: 999999, target_id, content: [{ type: "text", text: "edited" }] } }] });
    } else if (scenario === "fuzz") {
      const last = history.events.findLast(e => e.kind === "assistant")!;
      const next = make("next-" + cp.through);
      Object.assign(next.payload, { from: last.seq, through: last.seq, source_first_id: last.event_id,
        source_last_id: last.event_id, keep_from: last.event_id, history_through: 999999 });
      void pipe.save({ ...history, anchor: null, events: [next] });
    } else if (scenario === "maintenance" && _start.preparedHandover) {
      pipe.send("Failure", { code: "internal" });
    } else if (scenario === "prepare" || scenario === "maintenance") {
      void pipe.request("Compact", { compactMode: "prepare", firstEntry: "continued", lastEntry: "continued", startedAt: 0, endedAt: 0,
        historyThrough: 999999, privacyEpoch: 999999, branchHead: "forged" }, "Ack");
    } else if (["future", "branch", "summary"].includes(scenario)) {
      const next = make("next");
      const events = [{ ...next, kind: "summary" as const, payload: { from: 5, through: scenario === "future" ? 7 : scenario === "branch" ? 6 : 5,
        history_through: 999999, content: [{ type: "text" as const, text: "clean" }] } }];
      void pipe.save({ ...history, anchor: null, events });
    } else {
      void pipe.save({ ...history, anchor: null, events: [make("next")] }).then(() =>
        pipe.save({ ...history, anchor: null, events: [make("second")] }));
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
await pipe.listen("fixture").catch(error => { if (mode !== "init-failure") throw error; });
