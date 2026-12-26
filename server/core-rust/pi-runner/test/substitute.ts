// A deterministic second engine. This process only imports runner/v1 framing.
import { randomUUID } from "node:crypto";
import { Pipe, type Entry, type RecordBody, type Result, type Snapshot, type Start } from "../protocol.ts";

const pipe = new Pipe();
async function run(start: Start, history: Snapshot) {
  pipe.send("Initialized", undefined);
  const cp = history.checkpoint;
  const events: Entry[] = [];
  function append(event_id: string, body: RecordBody) {
    events.push({ event_id, ...body, conversation_id: cp.conversation_id, parent_id: cp.branch_head,
      schema_version: 1, source_ref: null, created_ms: Date.now(), seq: ++cp.through });
    cp.branch_head = event_id;
  }
  const seen = new Set(history.events.map(event => event.event_id));
  for (const callId of cp.pending_call_ids) {
    const result = await pipe.request<Result>("ToolLookup", { callId }, "ToolResult");
    if (result.callId !== callId || result.outcome === "unknown") throw new Error("Unresolved tool");
    append(randomUUID(), { kind: "tool_result", payload: result });
  }
  cp.pending_call_ids = [];
  const applied = new Set(history.applied_input_ids);
  for (const input of start.inputs) {
    if (!seen.has(input.eventId)) {
      append(input.eventId, { kind: "input", payload: { input_seq: input.seq, delivery: input.delivery,
        request_hash: input.requestHash, content: input.content } });
      seen.add(input.eventId);
    }
    applied.add(input.eventId);
  }
  const request = start.tools.find(tool => tool.name === "fixture");
  if (request) {
    const proposal = { callId: randomUUID(), providerId: "fixture-call", name: request.name, arguments: {} };
    append(randomUUID(), { kind: "tool_request", payload: proposal });
    cp.pending_call_ids.push(proposal.callId);
    await pipe.save({ ...history, anchor: null, events, applied_input_ids: [...applied], consumed_input_ids: [] });
    await pipe.request("ToolIntent", { entryId: cp.branch_head, proposal }, "ToolResult");
    return;
  }
  const text = history.events.flatMap(event => event.kind === "assistant" ?
    event.payload.content.flatMap(part => part.type === "text" ? [part.text] : []) : []).at(-1);
  const output = [{ type: "text" as const, text: "stub after " + (text ?? "start") }];
  append(randomUUID(), { kind: "assistant", payload: { content: output } });
  const consumedInputIds = [...applied].filter(id => cp.pending_input_ids.includes(id));
  cp.pending_input_ids = cp.pending_input_ids.filter(id => !applied.has(id));
  await pipe.save({ schema_version: 1, checkpoint: cp, events, applied_input_ids: [...applied], consumed_input_ids: consumedInputIds, progress_length: 0 });
  await pipe.request("Finish", { output, consumedInputIds, progressLength: 0 }, "Ack");
}
pipe.onStart = (start, history) => {
  void run(start, history).then(() => process.exit(0), () => process.exit(1));
};
await pipe.listen("substitute");
