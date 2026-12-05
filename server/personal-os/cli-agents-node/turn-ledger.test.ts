import { expect, it } from "vitest";
import { boundedDigest, consumeRecord, emptyLedger } from "./turn-ledger.ts";

it("splits real Claude prompts, ignores queued metadata and associates successful command results", () => {
  const state = emptyLedger();
  let offset = 0;
  const add = (type: string, content: unknown, fields = {}) => consumeRecord(state,"claude",{
    timestamp: new Date(1700000000000 + offset).toISOString(), type, uuid: "id-"+offset, message: {content}, ...fields
  }, offset++);
  add("user","first");
  add("attachment", "", { attachment: { type: "queued_command", prompt: "queued", commandMode: "prompt" } });
  const tool = (id: string, name: string, input: unknown) => add("assistant",[{ type: "tool_use", id, name, input }]);
  const result = (id: string, content: string, error = false) => add("user",[{ type: "tool_result", tool_use_id: id, content, is_error: error }]);
  tool("p","TodoWrite",{ todos: [{ content: "one", status: "completed" }] });
  tool("c","Bash",{ command: "git commit -m work" }); result("c","[main abc1234] work");
  tool("x","Bash",{ command: "git push origin main" }); result("x","rejected",true);
  tool("y","Bash",{ command: "git push origin main" }); result("y","done");
  expect(add("user","second")[0]).toMatchObject({ prompt:"first", outcome:"end", plan: {done:["one"]}, events:[
    {kind:"commit",label:"提交 abc1234"},{kind:"push",label:"推送 main"}] });
  tool("p2","TodoWrite",{ todos: [{ content: "one", status: "completed" }] });
  expect(add("user","[Request interrupted by user]")[0]).toMatchObject({ prompt:"second", outcome:"interrupted", plan:{done:[]} });
  expect(state.open).toBeNull();
});

it("resumes a Codex turn from serialised state and bounds the actual encoded payload", () => {
  let state = emptyLedger();
  const record = (type: string, payload: unknown, offset: number) =>
    consumeRecord(state,"codex",{ type, payload, timestamp:"2026-11-20T12:00:00Z" },offset);
  record("event_msg",{ type:"task_started", turn_id:"one" },0);
  record("response_item",{ type:"message", role:"user", content:[{type:"input_text",text:"question"}] },1);
  state = JSON.parse(JSON.stringify(state));
  record("response_item",{ type:"function_call", name:"update_plan", arguments: JSON.stringify({
    plan:Array.from({length:64},(_,i) => ({step:"步骤".repeat(100)+i,status:"completed"}))
  }) },2);
  const [turn] = record("event_msg",{ type:"task_complete", turn_id:"one" },3);
  expect(turn).toMatchObject({ turnId:"one", prompt:"question", outcome:"end" });
  expect(Buffer.byteLength(JSON.stringify(boundedDigest(turn)))).toBeLessThanOrEqual(4096);
});
