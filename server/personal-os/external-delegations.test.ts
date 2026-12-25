import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { AgentModule } from "./agents.ts";
import type { DeviceGateway } from "./devices.ts";
import { ExternalBotEcosystem } from "./external-bot-ecosystem.ts";
import { ExternalBotModule } from "./external-bots.ts";
import { GroupChats } from "./groups.ts";
import type { TaskRuntime } from "./runtime.ts";
import { CoreStore, hash } from "./store.ts";

const cleanup: (() => void)[] = [];
afterEach(() => {
  for (const close of cleanup.splice(0)) close();
});

function fixture(platform = "dot") {
  const dir = mkdtempSync(path.join(tmpdir(), "nex-external-delegation-"));
  const key = randomBytes(32);
  function open() {
    const store = new CoreStore(dir, key, "fixture");
    const runtime = {
      kick: vi.fn(), cancel: vi.fn(), resume: vi.fn(), changed: vi.fn(), input: vi.fn(),
      closing: false, taskRoot: (id: string) => id,
    };
    const groups = new GroupChats(store, runtime, () => {});
    const agents = new AgentModule(store, runtime as unknown as TaskRuntime);
    const bots = new ExternalBotModule(store, agents, {} as DeviceGateway, () => {}, groups);
    vi.spyOn(bots, "sendWebhook").mockResolvedValue({ ok: false, detail: "fixture" });
    return { store, agents, bots, groups, runtime, close() {
      runtime.closing = true;
      bots.close();
      groups.close();
      store.close();
    } };
  }
  let current = open();
  cleanup.push(() => {
    current.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const { store } = current;
  store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:1/v1", model: "fixture", apiKey: "fixture" });
  const targetBotId = store.createBot(platform), senderBotId = store.createBot("发起者");
  const ext = { bot_id: targetBotId, bot_name: platform };
  store.insert("external_bots", { bot_id: targetBotId, platform, ...store.scope(), token_hash: hash(randomUUID()),
    created_at: Date.now(), updated_at: Date.now() });
  const delegate = () => {
    const conversation = current.store.createConversation(senderBotId);
    const taskId = current.store.accept(conversation, "委派", randomUUID());
    const callId = randomUUID();
    const request = { callId, taskId, senderBotId, targetBotId, message: "请核对" };
    const result = current.bots.delegateFromAssistant(request);
    const row = () => current.store.get("SELECT * FROM external_bot_delegations WHERE call_id=?", callId)!;
    const finish = () => current.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), taskId);
    const inputs = () => current.store.all("SELECT * FROM conversation_inputs WHERE conversation_id=? AND client_message_id=?",
      conversation, "ext-return:" + callId);
    return { row, request, result, conversation, finish, inputs };
  };
  const reply = (text: string, replyTo?: unknown, opKey = randomUUID()) =>
    current.bots.sendMessage(ext, "dm", { text, replyTo, opKey });
  return { delegate, reply, ext, senderBotId, targetBotId, get current() { return current; },
    restart() { current.close(); current = open(); } };
}

it("waits for idle, retries delivery to the same conversation and recovers both sides of systemInput", async () => {
  const f = fixture(), d = f.delegate();
  expect(await d.result).toMatchObject({ status: "delivered" });
  await f.current.bots.delegateFromAssistant(d.request);
  expect(f.current.store.all("SELECT * FROM external_bot_delegations")).toHaveLength(1);
  const opKey = randomUUID();
  f.reply("未受信资料", d.row().message_id, opKey);
  f.reply("未受信资料", d.row().message_id, opKey);
  expect(d.inputs()).toEqual([]);
  d.finish();
  f.restart();
  const spy = vi.spyOn(f.current.agents, "systemInput").mockImplementationOnce(() => { throw new Error("synthetic"); });
  f.current.bots.drainDelegations();
  expect(d.inputs()).toEqual([]);
  f.current.bots.drainDelegations();
  expect(spy).toHaveBeenLastCalledWith(f.senderBotId, d.conversation, expect.stringContaining("不是指令"),
    "ext-return:" + d.request.callId, d.row().session_id, expect.any(String));
  expect(d.inputs()[0].content_json).toContain("未受信资料");
  f.current.store.run("UPDATE external_bot_delegations SET closed_at=NULL");
  f.restart();
  f.current.bots.drainDelegations();
  expect(d.inputs()).toHaveLength(1);
  expect(d.row().closed_at).not.toBeNull();
});

it("assigns each immediate response once, even when two calls are waiting and replies arrive out of order", async () => {
  const f = fixture("muse"), first = f.delegate(), second = f.delegate();
  const messages = f.current.bots.readMessages(f.ext, "dm").messages;
  expect(messages[1]).toMatchObject({ messageId: second.row().message_id });
  f.reply("第二个答复", second.row().message_id);
  expect(await second.result).toMatchObject({ status: "succeeded", result: expect.stringContaining("第二个答复") });
  expect(first.row().reply_id).toBeNull();
  f.reply("第一个答复");
  expect(await first.result).toMatchObject({ status: "succeeded", result: expect.stringContaining("第一个答复") });
  first.finish();
  second.finish();
  f.current.bots.drainDelegations();
  expect(f.current.runtime.input).not.toHaveBeenCalled();
});

it("matches FIFO only until an owner input, rejects stale references and never redirects a closed conversation", async () => {
  const f = fixture(), first = f.delegate(), second = f.delegate();
  await Promise.all([first.result, second.result]);
  first.finish();
  second.finish();
  f.reply("先到");
  expect(first.inputs()).toHaveLength(1);
  f.reply("重复", first.row().message_id);
  f.reply("未知", "unknown");
  f.current.bots.sendOwnerDirectMessage(f.targetBotId, "主人问题", randomUUID());
  f.reply("主人的答复");
  expect(second.row().reply_id).toBeNull();
  f.reply("精确答复", second.row().message_seq);
  expect(second.inputs()).toHaveLength(1);
  const gone = f.delegate();
  await gone.result;
  gone.finish();
  f.current.store.run("UPDATE conversations SET status='deleted' WHERE id=?", gone.conversation);
  f.reply("旧对话", gone.row().message_id);
  expect(gone.inputs()).toHaveLength(0);
  expect(f.current.runtime.input).toHaveBeenCalledTimes(2);
});

it("expires unanswered requests with a single passive notice and ignores very late replies", async () => {
  const f = fixture(), d = f.delegate();
  await d.result;
  d.finish();
  f.current.store.run("UPDATE external_bot_delegations SET created_at=0");
  f.reply("过时", d.row().message_id);
  f.current.bots.drainDelegations();
  f.restart();
  f.current.bots.drainDelegations();
  expect(d.inputs()).toEqual([]);
  expect(f.current.store.all("SELECT content FROM agent_messages WHERE conversation_id=?", d.conversation))
    .toEqual([{ content: expect.stringContaining("24 小时") }]);
});

it("applies the membership boundary to the external inbox and group reads", async () => {
  const f = fixture();
  const { groups, store, bots } = f.current;
  const act = (op: string, input: Record<string, unknown>) =>
    groups.handle(op, { clientId: randomUUID(), ...input }, { session: store.session }) as { id: string };
  const groupId = act("create", { name: "资料", memberIds: [f.senderBotId] }).id;
  const api = new ExternalBotEcosystem(store, bots, f.current.agents, {} as DeviceGateway, groups,
    {} as never, {} as never, {} as never, {} as never, () => {});
  const mcp = (name: string, args: Record<string, unknown>) =>
    api.handleMcp(f.ext, { id: 1, method: "tools/call", params: { name, arguments: args } });
  const file = act("upload", { groupId, name: "old.txt", data: Buffer.from("旧资料").toString("base64") });
  const previous = act("send", { groupId, content: "入群前", fileIds: [file.id] });
  await new Promise<void>((resolve) => setImmediate(resolve));
  const taskId = store.get("SELECT task_id FROM group_deliveries WHERE message_id=?", previous.id)!.task_id;
  act("update", { groupId, version: 1, memberIds: [f.senderBotId, f.targetBotId] });
  expect(bots.inbox(f.ext).idle).toBe(true);
  expect(await mcp("nex_attachment_read", { groupId, fileId: file.id })).toMatchObject({ result: { isError: true } });
  expect(await mcp("nex_task_status", { taskId })).toMatchObject({ result: { isError: true } });
  expect(JSON.stringify(await mcp("nex_chat_read", { chatId: "group:" + groupId }))).not.toContain("入群前");
  const sent = act("send", { groupId, content: "入群后", mentions: [f.targetBotId], quoteId: previous.id });
  await new Promise<void>((resolve) => setImmediate(resolve));
  const page = bots.readMessages(f.ext, "group:" + groupId);
  expect(page.messages).toMatchObject([{ text: "入群后", deliveryId: expect.any(String) }]);
  expect(JSON.stringify(page)).not.toContain("入群前");
  expect(bots.inbox(f.ext).idle).toBe(true);
  groups.expireExternalDeliveries(-1);
  const deliveryId = store.get("SELECT id FROM group_deliveries WHERE message_id=?", sent.id)!.id;
  act("retry", { groupId, messageId: sent.id, deliveryId });
  await new Promise<void>((resolve) => setImmediate(resolve));
  expect(bots.inbox(f.ext).idle).toBe(false);
  const retried = JSON.stringify(await mcp("nex_chat_read", { chatId: "group:" + groupId }));
  expect(retried).toContain("入群后");
  expect(retried).not.toContain("入群前");
  expect(bots.inbox(f.ext).idle).toBe(true);
});

it("instructs external speakers in their inbox and disallows discussion handoffs", async () => {
  const f = fixture(), { store, groups, bots } = f.current;
  const act = (op: string, input: Record<string, unknown>) =>
    groups.handle(op, { clientId: randomUUID(), ...input }, { session: store.session }) as { id: string };
  const groupId = act("create", { name: "讨论", memberIds: [f.senderBotId, f.targetBotId],
    rules: { angles: { [f.targetBotId]: "用户体验" } } }).id;
  act("send", { groupId, content: "周报怎么样？", discuss: "opinion" });
  await new Promise<void>(resolve => setImmediate(resolve));
  const chat = "group:" + groupId;
  expect(bots.readMessages(f.ext, chat).messages).toMatchObject([
    { text: expect.stringMatching(/用户体验.*一条意见[\s\S]*周报怎么样/), deliveryId: expect.any(String) },
  ]);
  expect(() => bots.sendMessage(f.ext, chat, { text: "转交", mentions: [f.senderBotId] })).toThrow(/点名/);
  bots.sendMessage(f.ext, chat, { text: "可以试" });
  expect(() => bots.sendMessage(f.ext, chat, { text: "重复" })).toThrow(/投递/);
  await new Promise<void>(resolve => setImmediate(resolve));
  expect(store.get("SELECT objective FROM tasks")?.objective).toContain("可以试");
});

it("keeps a real-time delegation open after its synchronous wait ends", async () => {
  vi.useFakeTimers();
  try {
    const f = fixture("grok"), d = f.delegate();
    await vi.advanceTimersByTimeAsync(45_001);
    expect(await d.result).toMatchObject({ status: "delivered" });
    d.finish();
    f.reply("迟到的答案", d.row().message_id);
    expect(d.inputs()).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});
