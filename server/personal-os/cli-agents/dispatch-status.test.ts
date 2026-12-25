import type { CliSessionView } from "../../../shared/cli-agents.ts";
import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { createPersonalApp } from "../index.ts";
import { CoreStore } from "../store.ts";
import { readBoard } from "./board.ts";
import { readBotCollaborations } from "./bot-collaborations.ts";
import { decideDispatch } from "./dispatch-decision.ts";
import { DispatchStatusReader } from "./dispatch-status.ts";

const cleanup: (() => void | Promise<void>)[] = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse()) await close(); });

function temp() {
  const dir = mkdtempSync(path.join(tmpdir(), "dispatch-status-"));
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

async function fixture() {
  const app = await createPersonalApp({ dir: temp(), key: randomBytes(32), token: randomUUID(), identity: false,
    hostDevice: false, memoryRuntime: false, listen: false, serviceOrigin: "http://127.0.0.1:8080" });
  cleanup.push(() => app.close());
  vi.spyOn(app.runtime, "kick").mockImplementation(() => {});
  const { store, cliHub, cliTeams, botLinks, agents, jobs, groups } = app;
  store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:1/v1", model: "fixture", apiKey: "synthetic" });
  const bot = store.createBot("负责人"), other = store.createBot("同事");
  const main = agents.send(bot, "开始", randomUUID());
  const reader = new DispatchStatusReader(store, cliHub, cliTeams, botLinks, () => false);
  const cards = () => readBotCollaborations(store, cliHub, cliTeams, bot).collaborations;
  const send = async (name: string, task = main.taskId, by = bot) => {
    const key = `dev:codex:${name}`;
    const { dispatchId } = await botLinks.send({ bot_id: by, task_id: task }, key,
      { title: name, text: "不能泄漏的原始提示" }, async () => {});
    return { id: String(dispatchId), key };
  };
  const ask = async (name: string, task = main.taskId) => {
    const work = await send(name, task);
    store.run("UPDATE bot_cli_dispatches SET status='reviewing' WHERE id=?", work.id);
    await botLinks.review({ bot_id: bot, task_id: task }, { key: work.key, verdict: "needs_user", text: "限流吗",
      options: [{ label: "放行", detail: "先观察" }, { label: "限流" }] }, async () => {});
    return { ...work, questionId: cards().find(c => c.id === work.id)!.questionId!, answer: "放行" };
  };
  const decide = (data: Record<string, unknown>) => decideDispatch(store, data, store.session, agents, jobs, groups);
  return { app, store, bot, other, main, reader, cards, send, ask, decide };
}

it("scopes owner, topic and job snapshots before selection and keeps only bounded volatile context", async () => {
  const { app, bot, other, main, reader, send, store } = await fixture();
  const peer = app.agents.send(other, "接单", randomUUID());
  const hidden = await send("other", peer.taskId, other);
  const topic = app.agents.send(bot, "话题", randomUUID(), store.session, { newConversation: true });
  const job = app.jobs.start({ botId: bot, title: "后台", prompt: "跟进", sourceKey: randomUUID() });
  const topicWork = await send("topic", topic.taskId!);
  await send("background", job.taskId);
  const work = await send("main");
  expect(reader.read(main.taskId, { dispatchId: hidden.id, botId: other }).dispatches).toEqual([]);
  expect(reader.read(job.taskId, { key: topicWork.key }).dispatches).toEqual([]);
  expect(reader.read(topic.taskId!, { dispatchId: work.id }).dispatches).toEqual([]);
  expect(reader.read(main.taskId, { key: topicWork.key }).dispatches).toMatchObject([{ source: "话题", leadOffline: true }]);
  expect(reader.read(main.taskId, { key: "dev:codex:background" }).dispatches).toMatchObject([{ source: "后台任务" }]);
  expect(() => reader.read(main.taskId, { dispatchId: work.id, key: topicWork.key })).toThrow();
  expect(reader.summary(job.taskId)).toEqual([]);
  for (let i = 0; i < 9; i++) await send("task-" + i);
  store.run("UPDATE bot_cli_dispatches SET status='accepted' WHERE id=?", work.id);
  const data = reader.read(main.taskId, {});
  expect(data.truncated).toBe(true);
  expect(data.dispatches.length).toBeLessThanOrEqual(5);
  expect(JSON.stringify(data).length).toBeLessThanOrEqual(2500);
  expect(JSON.stringify(data)).not.toContain("原始提示");
  const summary = JSON.parse(app.agents.context(bot, main.taskId)).dispatches;
  expect(summary).toHaveLength(4);
  expect(JSON.stringify(summary).length).toBeLessThanOrEqual(400);
  expect(JSON.stringify(summary)).toContain(work.id);
  expect(app.runtime.promptParts(main.taskId).systemPrompt).not.toContain(work.id);
});

it("accepts one owner answer, hides pending decisions and reissues an unanswered question after settlement", async () => {
  const { app, store, main, bot, cards, ask, decide } = await fixture();
  const choice = await ask("limit");
  const attention = () => app.botLinks.attentionData().dispatches.get(choice.key);
  expect(attention()).toMatchObject({ questionId: choice.questionId, options: [{ label: "放行" }, { label: "限流" }] });
  const failure = vi.spyOn(app.runtime, "input").mockImplementationOnce(() => { throw new Error("发送失败"); });
  expect(() => decide(choice)).toThrow("发送失败");
  failure.mockRestore();
  expect(cards()[0].answer).toBeUndefined();
  expect(decide(choice)).toEqual({ ok: true });
  expect(decide(choice)).toEqual({ ok: true });
  expect(store.all("SELECT id FROM agent_messages WHERE role='user' AND content LIKE '%放行%'")).toHaveLength(1);
  expect(() => decide({ ...choice, answer: "限流" })).toThrow(expect.objectContaining({ status: 409 }));
  expect(cards()[0].answer?.pending).toBe(true);
  expect(attention()?.status).toBe("running");
  expect(app.botLinks.acceptDispatch(choice.id).accepted).toBe(false);
  expect(app.botLinks.listFor([{ key: choice.key } as CliSessionView])[0].dispatch?.status).toBe("running");
  expect(readBoard(store).dispatches[0].status).toBe("running");
  store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), main.taskId);
  const retry = cards()[0];
  expect(retry.answer?.pending).toBe(false);
  expect(retry.questionId).toBeTruthy();
  expect(retry.questionId).not.toBe(choice.questionId);
  expect(() => decide(choice)).toThrow(expect.objectContaining({ status: 409 }));
  decide({ ...choice, questionId: retry.questionId, answer: "限流" });
  await app.botLinks.send({ bot_id: bot, task_id: null }, choice.key, { text: "继续", dispatchId: choice.id }, async () => {});
  expect(cards()[0]).toMatchObject({ question: null, answer: { text: "限流", pending: false } });
});

it("tracks a topic answer even when the topic is busy and the answer has no task yet", async () => {
  const { app, store, bot, cards, ask, decide } = await fixture();
  const topic = app.agents.send(bot, "新话题", randomUUID(), store.session, { newConversation: true });
  decide(await ask("topic", topic.taskId!));
  expect(store.get("SELECT conversation_id FROM agent_topic_inputs WHERE status='pending'")?.conversation_id).toBe(topic.conversationId);
  expect(cards()[0].answer?.pending).toBe(true);
  store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), topic.taskId!);
  app.agents.drainTopics();
  expect(cards()[0].answer?.pending).toBe(true);
});

it("keeps the two groups and the main chat separate and replies to the group's lead", async () => {
  const { app, store, bot, other, main, reader, send, ask, decide } = await fixture();
  const group = async (name: string) => {
    const actor = { session: store.session };
    const { id } = app.groups.handle("create", { name, memberIds: [bot, other], leadId: bot, clientId: randomUUID() }, actor) as { id: string };
    app.groups.handle("send", { groupId: id, content: "开始", mentions: [bot], clientId: randomUUID() }, actor);
    await new Promise(resolve => setImmediate(resolve));
    const task = store.get("SELECT task_id FROM group_deliveries WHERE group_id=? AND bot_id=?", id, bot)!.task_id;
    store.insert("group_cli_sessions", { session_key: `dev:codex:${name}`, group_id: id });
    return { id, task: String(task) };
  };
  const a = await group("alpha"), b = await group("beta");
  const first = await ask("alpha", a.task);
  await send("beta", b.task);
  expect(reader.read(a.task, {}).dispatches).toMatchObject([{ dispatchId: first.id }]);
  expect(reader.read(b.task, { dispatchId: first.id }).dispatches).toEqual([]);
  expect(reader.read(main.taskId, {}).dispatches).toEqual([]);
  decide(first);
  expect(store.get(`SELECT m.group_id,m.sender_id,g.bot_id FROM group_messages m JOIN group_deliveries g ON g.message_id=m.id
    WHERE m.content=?`, first.answer)).toMatchObject({ group_id: a.id, sender_id: null, bot_id: bot });
  expect(() => app.groups.checkToolScope(a.task, "cli.send", { dispatchId: first.id, key: first.key })).not.toThrow();
});

it("uses the real rework boundary and retains a failed attempt without inventing old rounds", async () => {
  const { app, main, bot, store, cards, send } = await fixture();
  const job = await send("rework");
  const at = Date.now();
  store.run("UPDATE bot_cli_dispatches SET status='reviewing',result_reason='end',result_at=? WHERE id=?", at, job.id);
  await app.botLinks.review({ bot_id: bot, task_id: main.taskId }, { key: job.key, verdict: "rework", text: "修复" }, async () => {});
  expect(cards()[0].steps?.map(step => step.label)).toEqual(["做完了", "在返工"]);
  store.run("UPDATE bot_cli_dispatches SET status='reviewing',result_reason='error',result_at=sent_at+10 WHERE id=?", job.id);
  expect(cards()[0].steps?.at(-1)).toMatchObject({ state: "failed", label: "没做成" });
  store.run("UPDATE bot_cli_dispatches SET relay_json=NULL,result_at=NULL WHERE id=?", job.id);
  expect(cards()[0].steps).toEqual([]);
});

it("upgrades a 136 database without losing dispatches and reopens without reapplying 137", () => {
  const dir = temp(), key = randomBytes(32);
  let store = new CoreStore(dir, key, "fixture");
  const bot = store.createBot("旧单");
  store.insert("bot_cli_dispatches", { id: "legacy", bot_id: bot, title: "旧单", session_key: "dev:agy:old",
    status: "needs_user", question: "继续吗", sent_at: 1, created_at: 1, updated_at: 1 });
  for (const column of ["question_id","options_json","answered_id","answer_text","answer_at","answer_ref","relay_json","result_at"])
    store.db.exec(`ALTER TABLE bot_cli_dispatches DROP COLUMN ${column}`);
  store.db.exec("ALTER TABLE cli_team_workers DROP COLUMN progress_note; ALTER TABLE cli_team_workers DROP COLUMN progress_at; DELETE FROM schema_migrations WHERE version=137");
  store.close();
  for (let i = 0; i < 2; i++) {
    store = new CoreStore(dir, key, "fixture");
    expect(store.get("SELECT version FROM schema_migrations WHERE version=137")).toBeTruthy();
    expect(store.get("SELECT question,question_id,answer_ref FROM bot_cli_dispatches WHERE id='legacy'")).toEqual({ question: "继续吗", question_id: null, answer_ref: null });
    expect(store.get("SELECT progress_note,progress_at FROM cli_team_workers")).toBeUndefined();
    store.close();
  }
});
