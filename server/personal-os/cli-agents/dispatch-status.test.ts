import type { CliSessionView } from "../../../shared/cli-agents.ts";
import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { createPersonalApp } from "../index.ts";
import { CoreStore, hash } from "../store.ts";
import { readBoard } from "./board.ts";
import { readBotCollaborations } from "./bot-collaborations.ts";
import { decideDispatch } from "./dispatch-decision.ts";
import { DispatchStatusReader } from "./dispatch-status.ts";
import { REVIEW_QUESTION_MAX } from "./tool-args.ts";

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
  expect(summary).toHaveLength(5);
  expect(summary.at(-1)).toBe("另有 8 单进行中，用 cli.status 查");
  expect(JSON.stringify(summary).length).toBeLessThanOrEqual(640);
  expect(JSON.stringify(summary)).toContain(work.id);
  expect(app.runtime.promptParts(main.taskId).systemPrompt).not.toContain(work.id);
});

it("keeps technical titles, full questions and choice labels without inventing activity", async () => {
  const { store, ask, main, reader } = await fixture();
  const choice = await ask("deps");
  const title = "npm 依赖升级" + "甲".repeat(32);
  const question = "Redis 断开时\n  npm run verify 怎么办？" + "乙".repeat(950);
  store.run("UPDATE bot_cli_dispatches SET title=?,question=? WHERE id=?", title + "超长", question, choice.id);
  const detail = () => reader.read(main.taskId, { key: choice.key });
  expect(detail()).toMatchObject({ truncated: false, dispatches: [{
    title, question: question.replace(/\s+/gu, " "), options: ["放行", "限流"],
  }] });
  expect(JSON.stringify(detail())).not.toContain("先观察");
  expect(detail().dispatches[0]).not.toHaveProperty("members.0.activity");
  const summary = reader.summary(main.taskId);
  expect(summary[0]).toContain(title.slice(0, 24) + " ");
  expect(summary[0]).toContain("没有最近动静");
  expect(summary[0]).not.toContain("未知");
  expect(JSON.stringify(summary).length).toBeLessThanOrEqual(640);
  const full = '"'.repeat(REVIEW_QUESTION_MAX);
  store.run("UPDATE bot_cli_dispatches SET question=? WHERE id=?", full, choice.id);
  expect(detail().dispatches[0]).toMatchObject({ question: full });
  const secret = "sk-1234567890123456";
  store.run("UPDATE bot_cli_dispatches SET title=?,question=? WHERE id=?", secret, secret, choice.id);
  expect(JSON.stringify(detail())).not.toContain(secret);
  expect(JSON.stringify(reader.summary(main.taskId))).not.toContain(secret);
});

it("uses the Bot title for solo cards and only infers wrap-up from this round's worker report", async () => {
  const { store, cards, main, reader, send } = await fixture();
  const work = await send("solo");
  const lead = () => cards()[0].members[0].activity;
  store.run("UPDATE bot_cli_dispatches SET title=? WHERE id=?", "npm  \n依赖升级", work.id);
  expect(lead()).toBe("npm 依赖升级");
  expect(reader.read(main.taskId, { key: work.key }).dispatches[0]).not.toHaveProperty("members.0.activity");
  store.run("UPDATE bot_cli_dispatches SET title=? WHERE id=?", "npm sk-1234567890123456", work.id);
  expect(lead()).not.toContain("sk-1234567890123456");
  store.run("UPDATE bot_cli_dispatches SET title='' WHERE id=?", work.id);
  expect(lead()).toBe("");

  const times = { created_at: Date.now(), updated_at: Date.now() };
  store.insert("cli_team_runs", { ...times, id: "run", lead_key: work.key, device_id: "dev",
    title: "协作", cwd: "/repo", limits_json: "{}", status: "active" });
  store.run("UPDATE bot_cli_dispatches SET team_runs_json=? WHERE id=?", JSON.stringify([{ id: "run", round: 0 }]), work.id);
  expect(lead()).toBe("");
  store.insert("cli_team_workers", { ...times, id: "worker", run_id: "run", name: "codex-1", engine: "codex",
    device_id: "dev", cwd: "/repo", title: "检查依赖", permissions: "full", status: "active" });
  store.insert("cli_team_tasks", { ...times, id: "task", run_id: "run", worker_id: "worker",
    title: "检查依赖", spec: store.encrypt("检查依赖"), status: "running", rounds: 1 });
  store.insert("cli_team_dispatches", { ...times, id: "turn", task_id: "task", worker_id: "worker", status: "running" });
  expect(lead()).toBe("");
  store.run("UPDATE cli_team_dispatches SET status='reported',settled_at=? WHERE id='turn'", Date.now());
  expect(lead()).toBe("核对协作结果");
  store.run("UPDATE bot_cli_dispatches SET rework_count=1 WHERE id=?", work.id);
  expect(lead()).toBe("");
});

it("reserves room for the omitted count when four questions and a recent result compete", async () => {
  const { store, ask, main, reader, send } = await fixture();
  const done = await send("done");
  store.run("UPDATE bot_cli_dispatches SET status='accepted' WHERE id=?", done.id);
  for (let i = 0; i < 4; i++) {
    const choice = await ask("question-" + i);
    store.run("UPDATE bot_cli_dispatches SET question=? WHERE id=?", '😀"'.repeat(300), choice.id);
  }
  const lines = reader.summary(main.taskId);
  expect(lines.at(-1)).toBe("另有 1 单进行中，用 cli.status 查");
  expect(lines[3]).toContain(done.id);
  expect(JSON.stringify(lines).length).toBeLessThanOrEqual(640);
});

it("notifies a worker only after the answer receipt commits, never on rollback", async () => {
  const { app, store, main, ask, decide, cards } = await fixture();
  const choice = await ask("commit");
  const notify = vi.spyOn(app.runtime, "notifyAcceptedInput").mockImplementation(() => {
    expect(store.db.isTransaction).toBe(false);
    expect(cards()[0].answer?.pending).toBe(true);
  });
  store.db.exec(`CREATE TEMP TRIGGER reject_answer BEFORE UPDATE OF answer_ref ON bot_cli_dispatches
    BEGIN SELECT RAISE(ABORT, '回执写入失败'); END`);
  expect(() => decide(choice)).toThrow("回执写入失败");
  expect(notify).not.toHaveBeenCalled();
  expect(cards()[0].answer).toBeUndefined();
  store.db.exec("DROP TRIGGER reject_answer");
  decide(choice);
  expect(notify).toHaveBeenCalledExactlyOnceWith(main.conversationId, main.taskId);
});

it("keeps a committed answer successful and runs later callbacks if a notification throws", async () => {
  const { app, store, ask, decide, cards } = await fixture();
  const choice = await ask("notify");
  const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
  const notify = vi.spyOn(app.runtime, "notifyAcceptedInput");
  const last = vi.fn();
  try {
    const result = store.transaction(() => {
      store.afterCommit(() => { throw new Error("通知失败"); });
      const receipt = decide(choice);
      store.afterCommit(last);
      return receipt;
    });
    expect(result).toEqual({ ok: true });
    expect(cards()[0].answer?.pending).toBe(true);
    expect(warn).toHaveBeenCalledOnce();
    expect(notify).toHaveBeenCalledOnce();
    expect(last).toHaveBeenCalledOnce();
  } finally { warn.mockRestore(); }
});

it.each(["paused", "needs_reconciliation"])("restores attention while an answer task is %s", async status => {
  const { app, store, bot, main, ask, decide, cards } = await fixture();
  const choice = await ask("pause");
  decide(choice);
  const notify = vi.spyOn(app.cliAttention, "notify");
  store.run("UPDATE tasks SET status=? WHERE id=?", status, main.taskId);
  await Promise.resolve();
  expect(notify).toHaveBeenCalled();
  expect(cards()[0]).toMatchObject({ question: "限流吗", answer: { pending: false } });
  expect(app.botLinks.attentionData().dispatches.get(choice.key)?.status).toBe("needs_user");
  expect(JSON.parse(app.agents.context(bot, main.taskId))).not.toHaveProperty("answeredDispatch");
  notify.mockClear();
  store.run("UPDATE tasks SET status='queued' WHERE id=?", main.taskId);
  await Promise.resolve();
  expect(notify).toHaveBeenCalled();
  expect(cards()[0].answer?.pending).toBe(true);
});

it.each(["cancel", "edit"])("refreshes attention on %s of a queued topic answer", async action => {
  const { app, store, bot, ask, decide, cards } = await fixture();
  const topic = app.agents.send(bot, "新话题", randomUUID(), store.session, { newConversation: true });
  const choice = await ask("queue", topic.taskId!);
  decide(choice);
  const message = String(store.get("SELECT message_id FROM agent_topic_inputs WHERE status='pending'")!.message_id);
  const notify = vi.spyOn(app.cliAttention, "notify");
  if (action === "cancel") app.agents.cancelMessage(bot, topic.conversationId, message);
  else app.agents.editTopic(bot, topic.conversationId, message, "新的消息", randomUUID());
  await Promise.resolve();
  expect(notify).toHaveBeenCalled();
  expect(cards()[0].answer?.pending).toBe(false);
  expect(app.botLinks.attentionData().dispatches.get(choice.key)?.status).toBe("needs_user");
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
  expect(store.all("SELECT content FROM agent_messages WHERE role='user' AND content LIKE '%放行%'")).toEqual([{ content: "limit：放行" }]);
  expect(JSON.parse(app.agents.context(bot, main.taskId))).toMatchObject({
    answeredDispatch: { dispatchId: choice.id, key: choice.key, question: "限流吗", answer: "放行" },
    answeredDispatchPolicy: expect.stringMatching(/cli.send.*不带 title/),
  });
  expect(() => decide({ ...choice, answer: "限流" })).toThrow(expect.objectContaining({ status: 409, message: "已经答过了" }));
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
  expect(JSON.parse(app.agents.context(bot, main.taskId))).not.toHaveProperty("answeredDispatch");
  expect(() => decide(choice)).toThrow(expect.objectContaining({ status: 409, message: "问题已经更新，请看最新的" }));
  decide({ ...choice, questionId: retry.questionId, answer: "限流" });
  await app.botLinks.send({ bot_id: bot, task_id: null }, choice.key, { text: "继续", dispatchId: choice.id }, async () => {});
  expect(cards()[0]).toMatchObject({ question: null, answer: { text: "限流", pending: false } });
});

it("tracks a topic answer even when the topic is busy and the answer has no task yet", async () => {
  const { app, store, bot, cards, ask, decide } = await fixture();
  const topic = app.agents.send(bot, "新话题", randomUUID(), store.session, { newConversation: true });
  const choice = await ask("topic", topic.taskId!);
  decide(choice);
  expect(JSON.parse(app.agents.context(bot, topic.taskId!))).not.toHaveProperty("answeredDispatch");
  expect(store.get("SELECT conversation_id FROM agent_topic_inputs WHERE status='pending'")?.conversation_id).toBe(topic.conversationId);
  expect(cards()[0].answer?.pending).toBe(true);
  store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), topic.taskId!);
  app.agents.drainTopics();
  expect(cards()[0].answer?.pending).toBe(true);
  const input = store.get("SELECT task_id FROM agent_topic_inputs WHERE status='accepted' AND content='topic：放行'")!;
  expect(JSON.parse(app.agents.context(bot, String(input.task_id))).answeredDispatch)
    .toEqual({ dispatchId: choice.id, key: choice.key, question: "限流吗", answer: "放行" });
  const notify = vi.spyOn(app.cliAttention, "notify");
  store.run("UPDATE tasks SET status='paused' WHERE id=?", input.task_id);
  await Promise.resolve();
  expect(notify).toHaveBeenCalled();
  expect(cards()[0].answer?.pending).toBe(false);
});

it("delivers a job answer only to the receiving job, then drops the context on continuation", async () => {
  const { app, main, bot, ask, decide } = await fixture();
  const job = app.jobs.start({ botId: bot, title: "后台", prompt: "跟进", sourceKey: randomUUID() });
  const choice = await ask("job", job.taskId);
  decide(choice);
  expect(JSON.parse(app.agents.context(bot, job.taskId)).answeredDispatch)
    .toEqual({ dispatchId: choice.id, key: choice.key, question: "限流吗", answer: "放行" });
  expect(JSON.parse(app.agents.context(bot, main.taskId))).not.toHaveProperty("answeredDispatch");
  await app.botLinks.send({ bot_id: bot, task_id: job.taskId }, choice.key, { text: "继续", dispatchId: choice.id }, async () => {});
  expect(JSON.parse(app.agents.context(bot, job.taskId))).not.toHaveProperty("answeredDispatch");
});

it("routes a previous main chat's answer to its replacement even while the old task settles", async () => {
  const { app, store, bot, main, ask, decide } = await fixture();
  const choice = await ask("reset");
  store.run("UPDATE conversations SET status='archived' WHERE id=?", main.conversationId);
  const current = app.agents.mainConversation(bot);
  expect(current).not.toBe(main.conversationId);
  decide(choice);
  const message = store.get("SELECT conversation_id,task_id FROM agent_messages WHERE content='reset：放行'")!;
  expect(message.conversation_id).toBe(current);
  expect(JSON.parse(app.agents.context(bot, String(message.task_id))).answeredDispatch.dispatchId).toBe(choice.id);
  expect(JSON.parse(app.agents.context(bot, main.taskId))).not.toHaveProperty("answeredDispatch");
});

it("rejects closed topics and stopped jobs without redirecting them into the main chat", async () => {
  const { app, store, bot, ask, decide, cards } = await fixture();
  const topic = app.agents.send(bot, "旧话题", randomUUID(), store.session, { newConversation: true });
  const job = app.jobs.start({ botId: bot, title: "后台", prompt: "跟进", sourceKey: randomUUID() });
  const choices = [await ask("topic", topic.taskId!), await ask("job", job.taskId)];
  store.run("UPDATE conversations SET status='archived' WHERE id=?", topic.conversationId);
  store.run("UPDATE agent_jobs SET stopped_at=? WHERE id=?", Date.now(), job.jobId);
  for (const choice of choices) {
    expect(() => decide(choice)).toThrow(expect.objectContaining({ status: 409, message: "这段对话已经结束，请直接在对话里回复" }));
  }
  expect(cards().some(c => c.answer)).toBe(false);
  expect(store.all("SELECT id FROM agent_messages WHERE role='user' AND content LIKE '%放行%'")).toHaveLength(0);
});

const drain = () => new Promise<void>(resolve => setImmediate(resolve));

async function groupAnswer() {
  const base = await fixture();
  const { app, bot, other, store, ask, decide } = base;
  const actor = { session: store.session };
  const { id: groupId } = app.groups.handle("create", { name: "协作", memberIds: [bot, other], leadId: bot,
    clientId: randomUUID() }, actor) as { id: string };
  app.groups.handle("send", { groupId, content: "开始", mentions: [bot], clientId: randomUUID() }, actor);
  await drain();
  const task = String(store.get("SELECT task_id FROM group_deliveries WHERE group_id=?", groupId)!.task_id);
  store.insert("group_cli_sessions", { session_key: "dev:codex:handover", group_id: groupId });
  const choice = await ask("handover", task);
  store.run("UPDATE bot_cli_dispatches SET question=? WHERE id=?", "npm 依赖升级 sk-1234567890123456", choice.id);
  decide(choice);
  const messageId = store.get("SELECT answer_ref FROM bot_cli_dispatches WHERE id=?", choice.id)!.answer_ref;
  const delivery = () => store.get("SELECT * FROM group_deliveries WHERE message_id=?", messageId)!;
  const transfer = () => app.groups.handle("update", { groupId, leadId: other, clientId: randomUUID(),
    version: store.get("SELECT version FROM native_groups WHERE id=?", groupId)!.version }, actor);
  return { ...base, choice, groupId, actor, task, messageId, delivery, transfer };
}

it.each(["queued", "running"])("moves a %s group answer without another owner message", async phase => {
  const { app, store, other, task, choice, cards, messageId, transfer, delivery } = await groupAnswer();
  if (phase === "running") {
    app.runtime.finishTask(task, "succeeded", "");
    await drain();
  }
  const before = delivery();
  expect(before.status).toBe(phase);
  const notify = vi.spyOn(app.cliAttention, "notify");
  transfer();
  expect(delivery()).toMatchObject({ id: before.id, bot_id: other, message_id: messageId, status: "queued", task_id: null });
  if (before.task_id) expect(store.get("SELECT status FROM tasks WHERE id=?", before.task_id)?.status).toBe("cancelled");
  await drain();
  expect(notify).toHaveBeenCalled();
  expect(cards()[0]).toMatchObject({ botId: other, answer: { pending: true } });
  expect(delivery().status).toBe("running");
  const prompt = String(store.get("SELECT objective FROM tasks WHERE id=?", delivery().task_id)!.objective);
  expect(prompt).toContain(choice.id);
  expect(prompt).toContain("npm 依赖升级");
  expect(prompt).not.toContain("sk-12345");
  notify.mockClear();
  store.run("UPDATE tasks SET status='needs_reconciliation' WHERE id=?", delivery().task_id);
  await Promise.resolve();
  expect(notify).toHaveBeenCalled();
  expect(cards()[0].answer?.pending).toBe(false);
  expect(store.all("SELECT id FROM group_messages WHERE sender_id IS NULL AND content='放行'")).toHaveLength(1);
});

it.each(["waiting", "queued", "running", "overlap"])("keeps a group answer through a %s consent transfer", async phase => {
  const { app, store, bot, other, groupId, actor, task, choice, cards, messageId, transfer, delivery } = await groupAnswer();
  const external = store.createBot("外部");
  store.insert("external_bots", { bot_id: external, platform: "dot", ...store.scope(), token_hash: hash(randomUUID()),
    created_at: Date.now(), updated_at: Date.now() });
  app.groups.handle("update", { groupId, memberIds: [bot, other, external], clientId: randomUUID(),
    version: store.get("SELECT version FROM native_groups WHERE id=?", groupId)!.version }, actor);
  app.runtime.finishTask(task, "succeeded", "");
  await drain();
  const original = String(delivery().task_id);
  expect(() => app.groups.checkToolScope(original, "cli.send", { key: choice.key, dispatchId: choice.id })).toThrow(/等主人确认/);
  const consent = () => app.groups.handle("dispatch-consent", { groupId, allow: true }, actor);
  const continuation = () => store.get("SELECT * FROM group_deliveries WHERE message_id=? AND stage LIKE 'consent:%'", messageId);
  if (phase !== "overlap") app.runtime.finishTask(original, "succeeded", "");
  expect(cards()[0]).toMatchObject({ question: null, answer: { pending: true } });
  expect(app.botLinks.attentionData().pendingAnswers.has(choice.id)).toBe(true);
  if (phase !== "waiting") consent();
  if (phase === "running") await drain();
  const oldTask = phase === "overlap" ? original : continuation()?.task_id;
  if (phase === "running") expect(oldTask).toBeTruthy();
  transfer();
  if (oldTask) expect(store.get("SELECT status FROM tasks WHERE id=?", oldTask)?.status).toBe("cancelled");
  expect(cards()[0]).toMatchObject({ botId: other, question: null, answer: { pending: true } });
  if (phase === "waiting") {
    expect(store.get("SELECT bot_id FROM group_dispatch_waits WHERE message_id=?", messageId)?.bot_id).toBe(other);
    expect(continuation()).toBeUndefined();
    consent();
  }
  expect(continuation()).toMatchObject({ bot_id: other, status: "queued", task_id: null });
  await drain();
  const resumed = continuation()!;
  expect(resumed.status).toBe("running");
  const prompt = String(store.get("SELECT objective FROM tasks WHERE id=?", resumed.task_id)!.objective);
  for (const part of ["已允许", choice.id, choice.key, "npm 依赖升级", choice.answer]) expect(prompt).toContain(part);
  expect(prompt).not.toContain("sk-12345");
  expect(store.all("SELECT id FROM group_deliveries WHERE message_id=? AND status IN ('queued','running')", messageId)).toHaveLength(1);
  expect(store.all("SELECT id FROM group_messages WHERE sender_id IS NULL AND content='放行'")).toHaveLength(1);
});

it("drains the old lead's queue when its detached task finally settles", async () => {
  const { app, bot, store, task, groupId, actor, transfer, delivery } = await groupAnswer();
  app.runtime.finishTask(task, "succeeded", "");
  await drain();
  const oldTask = String(delivery().task_id);
  vi.spyOn(app.runtime, "cancel").mockImplementationOnce(id => {
    store.run("UPDATE tasks SET status='cancelling' WHERE id=?", id);
  });
  transfer();
  const next = app.groups.handle("send", { groupId, mentions: [bot], content: "后续问题", clientId: randomUUID() }, actor) as { id: string };
  const status = () => store.get("SELECT status FROM group_deliveries WHERE message_id=?", next.id)?.status;
  await drain();
  expect(status()).toBe("queued");
  expect(store.get("SELECT id FROM group_deliveries WHERE task_id=?", oldTask)).toBeUndefined();
  app.runtime.finishTask(oldTask, "cancelled", "群任务已停止");
  await drain();
  expect(status()).toBe("running");
  expect(store.get("SELECT id FROM group_messages WHERE source_task=?", oldTask)).toBeUndefined();
});

it.each(["stop", "failure"])("refreshes an unstarted group answer on %s and clears it on transfer", async action => {
  const { app, store, task, choice, groupId, actor, messageId, cards, delivery, transfer } = await groupAnswer();
  if (action === "failure") {
    app.runtime.finishTask(task, "succeeded", "");
    await Promise.resolve();
    vi.spyOn(store, "accept").mockImplementationOnce(() => { throw new Error("启动失败"); });
  }
  const notify = vi.spyOn(app.cliAttention, "notify");
  if (action === "stop") app.groups.handle("stop", { groupId, messageId, deliveryId: delivery().id, clientId: randomUUID() }, actor);
  await drain();
  expect(notify).toHaveBeenCalled();
  expect(delivery().status).toBe(action === "stop" ? "stopped" : "failed");
  expect(cards()[0].answer?.pending).toBe(false);
  expect(app.botLinks.attentionData().dispatches.get(choice.key)?.status).toBe("needs_user");
  notify.mockClear();
  transfer();
  await Promise.resolve();
  expect(notify).toHaveBeenCalled();
  expect(store.get("SELECT answer_ref FROM bot_cli_dispatches WHERE id=?", choice.id)?.answer_ref).toBeNull();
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

async function teamCard(round = 0) {
  const base = await fixture();
  const { store, send, cards } = base;
  const work = await send("team");
  const at = Date.now();
  store.run("UPDATE bot_cli_dispatches SET rework_count=?,relay_json=? WHERE id=?",
    round, JSON.stringify(round ? [{ round, at }] : []), work.id);
  store.insert("cli_team_runs", { id: "run", lead_key: work.key, device_id: "dev", title: "团队", cwd: "/repo",
    limits_json: "{}", status: "active", created_at: at, updated_at: at });
  const worker = (name: string, start: number, end?: number, role = "实现") => {
    const times = { created_at: at + start, updated_at: at + (end ?? start) };
    store.insert("cli_team_workers", { ...times, id: name, run_id: "run", name, engine: "codex",
      device_id: "dev", cwd: "/repo", title: "处理", role, permissions: "full", status: "active" });
    store.insert("cli_team_tasks", { ...times, id: name, run_id: "run", worker_id: name,
      title: "处理", spec: store.encrypt("处理"), status: end ? "succeeded" : "running", rounds: 1 });
    store.insert("cli_team_dispatches", { ...times, id: name, task_id: name, worker_id: name,
      status: end ? "reported" : "running", settled_at: end ? at + end : null });
  };
  return { ...base, work, worker, card: () => cards().find(c => c.id === work.id)! };
}

it("masks secrets before clipping worker activity and next in both card and status", async () => {
  const { store, worker, card, reader, main, work } = await teamCard();
  worker("writer", 1);
  worker("later", 2);
  const secret = "sk-12345678901234567890";
  store.run("UPDATE cli_team_workers SET progress_note=? WHERE id='writer'", store.encrypt("甲".repeat(50) + " " + secret));
  store.run("DELETE FROM cli_team_dispatches WHERE worker_id='later'");
  store.run("UPDATE cli_team_tasks SET status='waiting',title=? WHERE id='later'", "乙".repeat(20) + " " + secret);
  expect(card().members.find(m => m.name === "writer")?.activity).toBe("已隐藏");
  expect(card().next).toBe("later 已隐藏");
  expect(JSON.stringify(reader.read(main.taskId, { key: work.key }))).not.toContain("sk-123");
  expect(JSON.stringify(reader.summary(main.taskId))).not.toContain("sk-123");
});

it("preserves a replaced reviewer's actual result but never prioritizes that reviewer", async () => {
  const { store, worker, card, reader, main, work, send } = await teamCard();
  worker("old", 1, 2, "审查");
  worker("new", 3, 4, "审查");
  store.run("UPDATE cli_team_workers SET status='failed',review_replaced_by='new' WHERE id='old'");
  expect(card().members.find(m => m.name === "old")).toMatchObject({ status: "reported", replaced: true });
  store.run("UPDATE cli_team_tasks SET status='failed' WHERE id='old'");
  expect(card().members.find(m => m.name === "old")?.status).toBe("failed");
  const latest = await send("latest");
  expect(reader.read(main.taskId, {}).dispatches).toMatchObject([
    { dispatchId: latest.id }, { dispatchId: work.id, members: [{ name: "lead" }] },
  ]);
});

it("marks overlap with an earlier long step even after an intervening step ends", async () => {
  const { worker, card } = await teamCard();
  worker("long", 1, 9);
  worker("short", 2, 3);
  worker("third", 4, 5);
  worker("after", 9, 10);
  const steps = card().steps!;
  expect(steps.map(s => [s.member, !!s.parallel])).toEqual([["long", false], ["short", true], ["third", true], ["after", false]]);
});

it("shows workers instead of a duplicate lead step for the same rework round", async () => {
  const { worker, card } = await teamCard(1);
  worker("writer", 1);
  expect(card().steps?.map(step => step.member)).toEqual(["writer"]);
});

it("omits an unobserved solo step for a legacy question without a result time", async () => {
  const { ask, store, cards } = await fixture();
  const work = await ask("legacy");
  store.run("UPDATE bot_cli_dispatches SET question_id=NULL,result_at=NULL,relay_json=NULL WHERE id=?", work.id);
  expect(cards()[0]).toMatchObject({ question: "限流吗", steps: [] });
});

it("falls back to aggregate finding counts when the review has an empty findings array", async () => {
  const { worker, card, store } = await teamCard();
  worker("reviewer", 1, 2, "审查");
  const report = { outcome: "succeeded", verdict: "fail", findings: [], findingCounts: [{ count: 1 }, { count: 2 }] };
  store.run("UPDATE cli_team_dispatches SET review_result=?", store.encrypt(JSON.stringify(report)));
  expect(card().steps?.[0].label).toBe("提了 3 处");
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

it("upgrades a 138 database without losing dispatches and reopens without reapplying 139", () => {
  const dir = temp(), key = randomBytes(32);
  let store = new CoreStore(dir, key, "fixture");
  const bot = store.createBot("旧单");
  store.insert("bot_cli_dispatches", { id: "legacy", bot_id: bot, title: "旧单", session_key: "dev:agy:old",
    status: "needs_user", question: "继续吗", sent_at: 1, created_at: 1, updated_at: 1 });
  for (const column of ["question_id","options_json","answered_id","answer_text","answer_at","answer_ref","relay_json","result_at"])
    store.db.exec(`ALTER TABLE bot_cli_dispatches DROP COLUMN ${column}`);
  store.db.exec("ALTER TABLE cli_team_workers DROP COLUMN progress_note; ALTER TABLE cli_team_workers DROP COLUMN progress_at; DELETE FROM schema_migrations WHERE version=139");
  store.close();
  for (let i = 0; i < 2; i++) {
    store = new CoreStore(dir, key, "fixture");
    expect(store.get("SELECT version FROM schema_migrations WHERE version=139")).toBeTruthy();
    expect(store.get("SELECT question,question_id,answer_ref FROM bot_cli_dispatches WHERE id='legacy'")).toEqual({ question: "继续吗", question_id: null, answer_ref: null });
    expect(store.get("SELECT progress_note,progress_at FROM cli_team_workers")).toBeUndefined();
    store.close();
  }
});
