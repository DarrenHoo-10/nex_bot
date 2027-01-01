import { mkdtemp, stat, readFile, appendFile, writeFile, readdir, rm } from "node:fs/promises";
import path from "node:path";
import os from "node:os";
import { expect, it, vi } from "vitest";
import type { CliItem } from "../../../shared/cli-agents.ts";
import { TurnLedger, boundedDigest, consumeRecord, emptyLedger } from "./turn-ledger.ts";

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
  add("user","compaction summary",{isCompactSummary:true});
  tool("p","TodoWrite",{ todos: [{ content: "one", status: "completed" }] });
  tool("c","Bash",{ command: "git commit -m work" }); result("c","[main abc1234] work");
  tool("x","Bash",{ command: "git push origin main" }); result("x","rejected",true);
  tool("pipe","Bash",{ command: "git push origin main 2>&1 | tail -5" }); result("pipe","rejected");
  tool("pipecommit","Bash",{ command: "git commit -m work | tail -1" }); result("pipecommit","[main 1234567] output");
  tool("y","Bash",{ command: "git push origin main 2>&1" }); result("y","done");
  expect(add("user","second")[0]).toMatchObject({ prompt:"first", outcome:"end", plan: {done:["one"]}, events:[
    {kind:"commit",label:"提交 abc1234"},{kind:"push",label:"推送 main"}] });
  tool("p2","TodoWrite",{ todos: [{ content: "one", status: "completed" }] });
  expect(add("user","[Request interrupted by user]")[0]).toMatchObject({ prompt:"second", outcome:"interrupted", plan:{done:[]} });
  expect(state.open).toBeNull();
});

it("checkpoints complete UTF-8 lines and resumes a partially written transcript after restart", async () => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "cli-ledger-test-")), file = path.join(dir,"transcript");
  const cursors = path.join(dir,"cursors"), ts = Date.now();
  const line = (uuid: string,type: string,text: string,at = ts) => JSON.stringify({
    type,uuid,timestamp:new Date(at).toISOString(),message:{content:text}
  });
  const calls: string[] = [];
  const start = (activity: number) => {
    const ledger = new TurnLedger(cursors, (_ref,turns) => { calls.push(...turns.map(t => t.turnId+" "+t.outcome)); return true; },1);
    ledger.offer({ ref:"claude:a", engine:"claude", file, activity });
    return ledger;
  };
  let ledger: TurnLedger | undefined;
  try {
    const complete = [line("ancient","user","old",ts-9*86400000),line("a","user","问题")].join("\n")+"\n";
    const partial = line("b","user","下一轮");
    await writeFile(file,complete+partial.slice(0,-1));
    ledger = start(ts);
    await vi.waitFor(async () => {
      const name = (await readdir(cursors)).find(n => n.endsWith(".json"));
      expect(JSON.parse(await readFile(path.join(cursors,name!), "utf8")).offset).toBe(Buffer.byteLength(complete));
    });
    ledger.close();
    await appendFile(file,partial.slice(-1)+"\n");
    ledger = start(ts+1);
    await vi.waitFor(async () => {
      const name = (await readdir(cursors)).find(n => n.endsWith(".json"));
      expect(JSON.parse(await readFile(path.join(cursors,name!), "utf8")).offset).toBe(Buffer.byteLength(complete+partial+"\n"));
      expect(calls).toEqual(["a open","a end","b open"]);
    });
  } finally { ledger?.close(); await rm(dir,{ recursive:true,force:true }); }
});

it("replays only recently ended file turns on reconnect and skips an oversized user record", async () => {
  const dir = await mkdtemp(path.join(os.tmpdir(),"cli-ledger-replay-"));
  const file = path.join(dir,"history"), cursors = path.join(dir,"cursors"), ts = Date.now();
  const line = (uuid: string, text: string, at: number) => JSON.stringify({type:"user", uuid, timestamp:at, message:{content:text}});
  const lines = [line("old","old",ts-7*3600000),line("large","x".repeat(16*1024*1024),ts-5000),
    line("recent","hello",ts-4000),line("open","next",ts-1000)];
  await writeFile(file,lines.join("\n")+"\n");
  const calls: string[] = [];
  let ledger: TurnLedger | undefined;
  try {
    for (const expected of [["old end","recent end","open open"],["recent end","open open"]]) {
      const prior = await readdir(cursors).catch(()=>[] as string[]);
      const priorInode = prior.length ? (await stat(path.join(cursors,prior[0]))).ino : undefined;
      calls.length = 0;
      ledger = new TurnLedger(cursors,(_ref,turns)=>{calls.push(...turns.map(t=>t.turnId+" "+t.outcome));return true;},1);
      ledger.offer({ref:"claude:a",engine:"claude",file,activity:ts});
      await vi.waitFor(async () => {
        expect(calls).toEqual(expected);
        const [name] = (await readdir(cursors)).filter(n=>n.endsWith(".json"));
        expect(JSON.parse(await readFile(path.join(cursors,name),"utf8")).recent).toHaveLength(1);
        expect((await stat(path.join(cursors,name))).ino).not.toBe(priorInode);
      },{timeout:5000});
      ledger.close();
    }
  } finally { ledger?.close(); await rm(dir,{recursive:true,force:true}); }
});

it.each(["codex","zcode"] as const)("replays a %s database source with an unchanged marker", async engine => {
  const dir = await mkdtemp(path.join(os.tmpdir(),"cli-db-ledger-")), ts = Date.now();
  const items: CliItem[] = [
    {kind:"user", id:"old",text:"earlier",ts:ts-7*3600000},
    ...(engine === "codex" ? [{kind:"turn" as const,phase:"started" as const,id:"recent:started",ts:ts-4000}] : []),
    {kind:"user", id:"recent",text:"question",ts:ts-4000},
    {kind:"assistant", id:"reply",text:"answer",ts:ts-3000},
    ...(engine === "codex" ? [{kind:"turn" as const,phase:"ended" as const,id:"recent:ended",ts:ts-2000}] : []),
    {kind:"user",id:"open",text:"next",ts:ts-1000},
  ];
  const db = { marker:async()=>"marker", page:vi.fn(async()=>({items,more:false})) };
  let ledger: TurnLedger | undefined;
  try {
    for (const first of [true,false]) {
      const prior = await readdir(dir);
      const priorInode = prior.length ? (await stat(path.join(dir,prior[0]))).ino : undefined;
      const calls: string[] = [];
      ledger = new TurnLedger(dir,(_ref,turns)=>{
        calls.push(...turns.map(t=>t.turnId+"/"+t.prompt+"/"+t.reply)); return true;
      },1);
      ledger.offer({ref:`${engine}:a`,engine,activity:ts,app:{db,chat:{threadId:"a"}}});
      await vi.waitFor(async () => {
        expect(calls).toEqual([...(first ? ["old/earlier/"] : []),"recent/question/answer","open/next/"]);
        const [name] = (await readdir(dir)).filter(n=>n.endsWith(".json"));
        expect(JSON.parse(await readFile(path.join(dir,name),"utf8")).identity).toBe("marker");
        expect((await stat(path.join(dir,name))).ino).not.toBe(priorInode);
      });
      ledger.close();
    }
  } finally { ledger?.close(); await rm(dir,{recursive:true,force:true}); }
});

it("keeps Codex async questions out of the turn reply until the real answer", () => {
  const state = emptyLedger();
  const record = (payload: unknown, n: number) =>
    consumeRecord(state, "codex", { type: "event_msg", payload, timestamp: `2026-11-20T12:00:0${n}Z` }, n);
  record({ type: "task_started", turn_id: "t1" }, 0);
  record({ type: "item_completed", item: { type: "AgentMessage", id: "call_q", phase: "final_answer",
    delivery: "async", questions: [{ title: "Choose" }], text: "Choose" } }, 1);
  expect(state.open?.reply).toBe("");
  record({ type: "agent_message", delivery: "async", phase: "final_answer", message: "Choose" }, 2);
  expect(state.open?.reply).toBe("");
  record({ type: "item_completed", item: { type: "AgentMessage", id: "answer", phase: "final_answer", text: "Done" } }, 3);
  expect(record({ type: "task_complete", turn_id: "t1" }, 4)).toMatchObject([{ outcome: "end", reply: "Done" }]);
});

it("records a Codex failure even when task_complete has no last_agent_message", () => {
  const state = emptyLedger();
  const record = (payload: unknown, n: number) =>
    consumeRecord(state, "codex", { type: "event_msg", payload, timestamp: `2026-11-20T12:00:0${n}Z` }, n);
  record({ type: "task_started", turn_id: "t1" }, 0);
  expect(record({ type: "task_complete", turn_id: "t1", last_agent_message: null,
    error: { message: "failed to load workspace requirements: invalid data" } }, 1))
    .toMatchObject([{ turnId: "t1", outcome: "error", reply: "Codex 无法加载工作区要求" }]);
  expect(state.open).toBeNull();
});

it("records a Codex startup failure without task_started once and never overwrites another open turn", () => {
  const state = emptyLedger();
  const record = (payload: unknown, n: number) =>
    consumeRecord(state, "codex", { type: "event_msg", payload, timestamp: `2026-11-20T12:00:0${n}Z` }, n);
  const error = { message: "failed to load workspace requirements: invalid data", codex_error_info: "other" };
  // Startup failure with no preceding task_started is recorded once.
  expect(record({ type: "task_complete", turn_id: "boot-1", last_agent_message: null, error }, 0))
    .toMatchObject([{ turnId: "boot-1", outcome: "error", reply: "Codex 无法加载工作区要求" }]);
  expect(state.open).toBeNull();
  // Repeating the same turn_id must not create a duplicate digest.
  expect(record({ type: "task_complete", turn_id: "boot-1", last_agent_message: null, error }, 1)).toEqual([]);

  // A failure belonging to a different turn must not overwrite an earlier open turn's reply/outcome.
  record({ type: "task_started", turn_id: "t-open" }, 2);
  record({ type: "user_message", message: "fix nav" }, 3);
  record({ type: "agent_message", message: "working on nav" }, 4);
  expect(record({ type: "task_complete", turn_id: "boot-1", error }, 4)).toEqual([]);
  expect(state.open?.turnId).toBe("t-open");
  expect(record({ type: "task_complete", turn_id: "t-other", last_agent_message: null, error }, 5)).toMatchObject([
    { turnId: "t-open", prompt: "fix nav", outcome: "end", reply: "working on nav" },
    { turnId: "t-other", outcome: "error", reply: "Codex 无法加载工作区要求" },
  ]);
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
  record("compacted",{message:"context summary"},3);
  const [turn] = record("event_msg",{ type:"task_complete", turn_id:"one" },3);
  expect(turn).toMatchObject({ turnId:"one", prompt:"question", outcome:"end" });
  expect(Buffer.byteLength(JSON.stringify(boundedDigest(turn)))).toBeLessThanOrEqual(4096);
});

it("stores a request in the user's words, without the wrappers teams and harnesses put around it", () => {
  const state = emptyLedger();
  let offset = 0;
  const add = (content: string) => consumeRecord(state, "claude", {
    timestamp: new Date(1700000000000 + offset).toISOString(), type: "user", uuid: "u" + offset, message: { content },
  }, offset++);
  add('<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Claude · 审查","subtitle":"跟进要求 · 审查"} -->\n'
    + "[NexAgent team] From lead · message · 跟进要求 · 审查\n\n请复审第 3 条。");
  expect(add("next")[0]).toMatchObject({ prompt: "跟进 · 请复审第 3 条。" });

  const codex = emptyLedger();
  const record = (payload: unknown, second: number) =>
    consumeRecord(codex, "codex", { type: "event_msg", payload, timestamp: `2026-11-20T12:00:0${second}Z` }, second);
  record({ type: "task_started", turn_id: "c" }, 0);
  record({ type: "user_message", message: "# Files mentioned by the user:\n\n## a.png: /tmp/a.png\n\n## My request for Codex:\n把按钮改成蓝色\n" }, 1);
  expect(record({ type: "task_complete", turn_id: "c" }, 2)[0]).toMatchObject({ turnId: "c", prompt: "把按钮改成蓝色" });
});

it("keeps a Claude turn open during retrying api_error records and closes only on terminal api_error", () => {
  const state = emptyLedger();
  let offset = 0;
  const add = (fields: Record<string, unknown>) => consumeRecord(state, "claude", {
    timestamp: new Date(1700000000000 + offset * 1000).toISOString(), uuid: "id-" + offset, ...fields,
  }, offset++);
  expect(add({ type: "user", message: { content: "fix ios perf" } })).toEqual([]);
  expect(add({ type: "system", subtype: "api_error", retryAttempt: 1, maxRetries: 10, retryInMs: 500, error: { status: 529 } })).toEqual([]);
  expect(state.open).not.toBeNull();
  const terminal = add({ type: "system", subtype: "api_error", retryAttempt: 10, maxRetries: 10, error: { status: 529 } });
  expect(terminal).toHaveLength(1);
  expect(terminal[0]).toMatchObject({ prompt: "fix ios perf", outcome: "error" });
  expect(state.open).toBeNull();
});

it("closes a Claude assistant API failure with or without a prompt, excluding retries and sidechains", () => {
  const state = emptyLedger();
  const error = { type: "assistant", uuid: "failure", timestamp: 1700000000001, isApiErrorMessage: true, error: "authentication_failed" };
  const add = (fields: Record<string, unknown>) => consumeRecord(state, "claude", { ...error, ...fields }, 20);
  expect(add({})).toMatchObject([{ turnId: "failure", outcome: "error", reply: "模型服务的密钥无效或没有权限" }]);
  consumeRecord(state, "claude", { type: "user", timestamp: 1700000000002, uuid: "u", message: { content: "修复" } }, 40);
  expect(add({ isSidechain: true })).toEqual([]);
  expect(add({ retryAttempt: 1, maxRetries: 2 })).toEqual([]);
  expect(add({ retryAttempt: 2, maxRetries: 2 })).toMatchObject([{ prompt: "修复", outcome: "error" }]);
  expect(state.open).toBeNull();
});

it("extracts replyLead from the full reply before tail-slicing reply to 400 chars", () => {
  const state = emptyLedger();
  const longReply = [
    "好的，收到。",
    "## 修复摘要",
    "| 文件 | 说明 |",
    "| --- | --- |",
    "| a.ts | 调整 |",
    "已完成侧边栏摘要首句提取并补齐单测。",
    "补充细节：".repeat(120),
    "然后完全退出并重新打开 NexBot。",
  ].join("\n");
  consumeRecord(state, "claude", { type: "user", timestamp: 1700000000001, uuid: "u1", message: { content: "优化侧边栏摘要" } }, 1);
  consumeRecord(state, "claude", { type: "assistant", timestamp: 1700000000002, uuid: "a1", message: { content: longReply } }, 2);
  const finished = consumeRecord(state, "claude", { type: "user", timestamp: 1700000000003, uuid: "u2", message: { content: "继续" } }, 3);
  expect(finished).toHaveLength(1);
  expect(finished[0].replyLead).toBe("已完成侧边栏摘要首句提取并补齐单测。");
  expect(finished[0].reply).toContain("然后完全退出并重新打开 NexBot。");
  expect(Array.from(finished[0].reply).length).toBeLessThanOrEqual(400);
});
