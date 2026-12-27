// A deterministic model for the D08/D09 integration test. No network or provider.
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
    if (result.callId !== callId || result.outcome !== "succeeded") throw new Error("Unresolved tool");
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
  const resumed = history.events.some(event => event.kind === "tool_request" && event.payload.arguments.action === "skill.delete");
  async function execute(args: import("../protocol.ts").Call["arguments"]) {
    const proposal = { callId: randomUUID(), providerId: randomUUID(), name: "broker", arguments: args };
    const entryId = randomUUID();
    append(entryId, { kind: "tool_request", payload: proposal });
    cp.pending_call_ids.push(proposal.callId);
    await pipe.save({ ...history, anchor: null, events, applied_input_ids: [...applied], consumed_input_ids: [] });
    events.length = 0;
    const result = await pipe.request<Result>("ToolIntent", { entryId, proposal }, "ToolResult");
    if (result.callId !== proposal.callId || result.outcome !== "succeeded") throw new Error("Tool failed");
    append(randomUUID(), { kind: "tool_result", payload: result });
    cp.pending_call_ids = [];
    return result.result;
  }
  if (!resumed) {
    await execute({ action: "todo.save", title: "Broker check", date: null });
    const list = await execute({ action: "todo.list" }) as { items: Array<{title: string}> };
    if (!list.items.some(item => item.title === "Broker check")) throw new Error("Missing todo");
    const skill = await execute({ action: "skill.create", title: "Approval target", content: "Temporary assistant skill." }) as { id: string };
    await execute({ action: "skill.delete", skillId: skill.id, expectedVersion: 1 });
  }
  const output = [{ type: "text" as const, text: "broker approval complete" }];
  append(randomUUID(), { kind: "assistant", payload: { content: output } });
  const consumedInputIds = [...applied].filter(id => cp.pending_input_ids.includes(id));
  cp.pending_input_ids = cp.pending_input_ids.filter(id => !applied.has(id));
  await pipe.save({ schema_version: 1, checkpoint: cp, events, applied_input_ids: [...applied], consumed_input_ids: consumedInputIds, progress_length: 0 });
  await pipe.request("Finish", { output, consumedInputIds, progressLength: 0 }, "Ack");
}
// Parking for approval cancels this runner. The resumed process uses ToolLookup.
pipe.onCancel = () => process.exit(0);
pipe.onStart = (start, history) => {
  void run(start, history).then(() => process.exit(0), () => process.exit(1));
};
await pipe.listen("substitute");
