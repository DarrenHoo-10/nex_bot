import { randomBytes, randomUUID } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CoreStore, hash } from "./store.ts";
import { undoGroupDispatch } from "./group-schema-test-utils.ts";
import { taskAudience } from "./memory-scope.ts";
import { commonToolPrompt } from "./tool-catalog.ts";
import { GroupChats } from "./groups.ts";
import type { GroupHistory, PersonalGroup } from "../../shared/personal-groups.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const close of cleanups.splice(0)) await close();
});

function fixture() {
  const root = mkdtempSync(path.join(tmpdir(), "nex-group-fixture-"));
  const store = new CoreStore(root, randomBytes(32), "fixture-owner");
  const runtime = { kick: vi.fn(), cancel: vi.fn(), resume: vi.fn() };
  const service = new GroupChats(store, runtime, () => {});
  cleanups.push(() => {
    service.close();
    store.close();
    if (path.dirname(root) === tmpdir() && path.basename(root).startsWith("nex-group-fixture-"))
      rmSync(root, { recursive: true, force: true });
  });
  store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:1/v1", model: "fixture", apiKey: "fixture-only" });
  const a = store.createBot("研究"),
    b = store.createBot("写作"),
    actor = { session: store.session };
  const mutate = (op: string, fields: Record<string, unknown>) =>
    service.handle(op, { clientId: randomUUID(), ...fields }, actor) as { id: string; rootId: string };
  const groupId = mutate("create", { name: "周报", memberIds: [b, a] }).id;
  const history = () => service.handle("history", { groupId }, actor) as GroupHistory;
  const send = (content: string, mentions?: string[]) => mutate("send", { groupId, content, mentions });
  const tool = (action: string, bot: string, task: string, fields: Record<string, unknown>, callId = randomUUID()) =>
    service.tool(
      { id: callId, task_id: task, bot_id: bot, tool_name: "group." + action },
      { action: "group." + action, ...fields },
    ) as { id: string; rootId: string };
  const deliveryTask = (messageId: string, bot: string) =>
    String(
      store.get(
        "SELECT task_id FROM group_deliveries WHERE message_id=? AND bot_id=? AND stage!='summary'",
        messageId,
        bot,
      )?.task_id ?? "",
    );
  const external = (platform: "muse" | "dot" | "grok") => {
    const bot = store.createBot(platform);
    store.insert("external_bots", { bot_id: bot, platform, ...store.scope(), token_hash: hash(randomUUID()),
      created_at: Date.now(), updated_at: Date.now() });
    return bot;
  };
  const finish = (task: string, result: string, status = "succeeded") => {
    store.run("UPDATE tasks SET status=?,result_summary=?,ended_at=? WHERE id=?", status, result, Date.now(), task);
    store.transaction(() => service.settle(task));
  };
  return { service, store, runtime, actor, groupId, history, mutate, send, tool, deliveryTask, a, b, external, finish };
}

const drain = () => new Promise<void>((resolve) => setImmediate(resolve));

describe("owner group discussions", () => {
  function discussion() {
    const f = fixture(), groupId = f.groupId, c = f.store.createBot("工程", "评估工期。兼顾部署。");
    f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, c], rules: { angles: { [f.a]: "核对证据" } } });
    const ask = (fields: Record<string, unknown> = {}) =>
      f.mutate("send", { groupId, content: "试试周报？", discuss: "opinion", ...fields });
    const again = (quoteId: string) => ask({ quoteId, content: "再碰一轮", discuss: "respond" });
    const summary = (message: string) => String(f.store.get(
      "SELECT task_id FROM group_deliveries WHERE message_id=? AND stage='summary'", message)?.task_id ?? "");
    const objective = (task: string) => String(f.store.get("SELECT objective FROM tasks WHERE id=?", task)?.objective);
    return { ...f, c, ask, again, summary, objective };
  }

  it("uses the same readiness gate for history and sending, including external members", () => {
    const f = discussion(), groupId = f.groupId;
    const unavailable = new Set<string>([f.b]);
    vi.spyOn(f.store, "modelStatus").mockImplementation(bot => ({ ready: !unavailable.has(String(bot)) }));
    expect(f.history().canDiscuss).toBe(false);
    expect(() => f.ask()).toThrow(/负责助手/);
    unavailable.delete(f.b);
    unavailable.add(f.a);
    expect(f.history().canDiscuss).toBe(true);
    expect(() => f.ask({ mentions: [f.a] })).toThrow(/不可用/);
    f.ask();
    expect(f.history().deliveries.map(d => d.botId)).toEqual([f.c, f.b]);
    unavailable.add(f.c);
    expect(f.history().canDiscuss).toBe(false);
    expect(() => f.ask({ mentions: [f.b] })).toThrow(/发言成员/);
    const dot = f.external("dot");
    unavailable.add(dot);
    f.mutate("update", { groupId, version: 2, memberIds: [f.b, dot] });
    expect(f.history().canDiscuss).toBe(true);
    expect(() => f.ask()).not.toThrow();
    f.mutate("update", { groupId, version: 3, archived: true });
    expect(f.history().canDiscuss).toBe(false);
    expect(() => f.ask()).toThrow(/归档/);
  });

  it("keeps sparse overrides, validates membership and falls back to the first sentence", async () => {
    const f = discussion(), groupId = f.groupId;
    const patch = (angles: unknown, version = 2) => f.mutate("update", { groupId, version, rules: { angles } });
    const stored = () => JSON.parse(String(f.store.get("SELECT rules FROM native_groups WHERE id=?", groupId)!.rules));
    expect(stored()).toEqual({ angles: { [f.a]: "核对证据" } });
    for (const angles of [[], null, { stranger: "用户" }, { [f.c]: 42 }, { [f.c]: "字".repeat(41) }])
      expect(() => patch(angles)).toThrow();
    patch({ [f.c]: "算成本" });
    expect(stored().angles).toEqual({ [f.a]: "核对证据", [f.c]: "算成本" });
    patch({ [f.c]: "" }, 3);
    f.mutate("update-defaults", { version: 1, rules: { history: 17, instructions: "继续继承" } });
    expect(f.history().group).toMatchObject({ inheritsRules: true, rules: { history: 17, instructions: "继续继承" } });
    const round = f.ask();
    await drain();
    expect(f.service.prompt(f.deliveryTask(round.id, f.c))).toContain("只从「评估工期」");
    expect(f.service.prompt(f.deliveryTask(round.id, f.a))).toContain("只从「核对证据」");
    f.mutate("update", { groupId, version: 4, memberIds: [f.b, f.c] });
    expect(stored()).toEqual({});
    expect(f.history().group.rules.angles).toEqual({});
  });

  it("uses only explicit mentions, rejects invalid requests and never turns an ordinary quote into a round", () => {
    const f = discussion(), groupId = f.groupId, clientId = randomUUID();
    const fields = { mentions: [f.c, f.c], clientId };
    expect(f.ask(fields)).toEqual(f.ask(fields));
    expect(f.history().deliveries.map(d => [d.stage, d.botId])).toEqual([["opinion", f.c], ["summary", f.b]]);
    f.ask({ mentions: [f.b, f.a] });
    expect(f.history().deliveries.slice(2).map(d => [d.stage, d.botId])).toEqual([["opinion", f.a], ["summary", f.b]]);
    expect(() => f.ask({ mentions: [f.b] })).toThrow(/发言成员/);
    expect(() => f.ask({ discuss: "invented" })).toThrow();
    expect(() => f.ask({ mentions: ["left"] })).toThrow();
    expect(() => f.again(f.send("普通消息").id)).toThrow();
    expect(() => f.service.handle("send", { groupId, clientId: randomUUID(), discuss: "opinion", content: "讨论" },
      { ...f.actor, bot: f.c })).toThrow(/仅主人/);
    f.mutate("update", { groupId, version: 2, memberIds: [f.b] });
    expect(f.history().canDiscuss).toBe(false);
    expect(() => f.ask()).toThrow(/发言/);
    expect(() => f.ask({ mentions: [f.b] })).toThrow(/发言/);
    f.mutate("update", { groupId, version: 3, memberIds: [] });
    expect(f.history().canDiscuss).toBe(false);
    expect(() => f.ask()).toThrow(/负责助手/);
  });

  it("delivers each opinion immediately, permits one response round and preserves a long quote on assignment", async () => {
    const f = discussion(), groupId = f.groupId;
    const check = (task: string, action: string, extra = {}) => f.service.checkToolScope(task, action, { groupId, ...extra });
    const readOnly = (task: string) => {
      for (const action of ["cli.start", "cli.send", "job.start", "agent.delegate", "group.send", "group.update",
        "device.exec", "device.linux_command", "device.computer", "todo.save", "memory.write", "connector.call", "unknown"])
        expect(() => check(task, action)).toThrow(/只讨论/);
      expect(() => check(task, "web.fetch", { method: "POST" })).toThrow(/只讨论/);
      for (const action of ["web.fetch", "group.history", "group.file", "tool.search"])
        expect(() => check(task, action)).not.toThrow();
    };
    const first = f.ask();
    await drain();
    expect(f.history().messages[0].discuss).toBe("opinion");
    expect(f.history().deliveries.map(d => d.botId)).toEqual([f.a, f.c, f.b]);
    readOnly(f.deliveryTask(first.id, f.a));
    f.finish(f.deliveryTask(first.id, f.c), "能做");
    await drain();
    expect(f.history().messages.at(-1)?.part).toBe("opinion");
    expect(f.summary(first.id)).toBe("");
    f.finish(f.deliveryTask(first.id, f.a), "样本还少");
    await drain();
    readOnly(f.summary(first.id));
    expect(f.objective(f.summary(first.id))).toContain("能做");
    expect(f.service.prompt(f.summary(first.id))).toContain("没谈拢");
    const conclusion = "**先试一周**" + "材料".repeat(1700) + "末尾";
    f.finish(f.summary(first.id), conclusion);
    const closing = f.history().messages.at(-1)!;
    expect(closing.part).toBe("summary");
    const second = f.again(closing.id);
    expect(f.again(closing.id)).toEqual(second);
    await drain();
    expect(f.history().messages.at(-1)?.discuss).toBe("respond");
    for (const bot of [f.a, f.c]) {
      const task = f.deliveryTask(second.id, bot);
      readOnly(task);
      for (const text of ["能做", "样本还少", conclusion]) expect(f.objective(task)).toContain(text);
      f.finish(task, "赞成试用");
    }
    await drain();
    expect(f.history().messages.at(-1)?.part).toBe("respond");
    f.finish(f.summary(second.id), "试用一周");
    expect(() => f.again(f.history().messages.at(-1)!.id)).toThrow();
    expect(f.history().deliveries.filter(d => d.stage === "summary")).toHaveLength(2);
    const last = f.history().messages.at(-1)!;
    const assign = (bot: string, quoteId = last.id) =>
      f.mutate("send", { groupId, quoteId, content: "就按这个做，做完告诉我", mentions: [bot], assign: true });
    const taken = assign(f.a);
    expect(assign(f.a)).toEqual(taken);
    expect(() => assign(f.c)).toThrow(/已经有后续/);
    expect(() => assign(f.c, closing.id)).toThrow(/已经有后续/);
    const job = f.mutate("send", { groupId, quoteId: closing.id, content: "就按这个做，做完告诉我", mentions: [f.c] });
    await drain();
    const assigned = f.deliveryTask(job.id, f.c);
    expect(f.objective(assigned)).toContain(conclusion);
    expect(f.service.prompt(assigned)).toContain("写代码");
    expect(() => check(assigned, "group.send")).not.toThrow();
    expect(() => check(assigned, "cli.start")).toThrow(/负责助手/);
  });

  it.each(["failed", "left", "timeout"])("summarizes without %s speakers and excludes them from follow-up", async mode => {
    const f = discussion(), groupId = f.groupId;
    const other = mode === "timeout" ? f.external("dot") : f.c;
    if (mode === "timeout") f.mutate("update", { groupId, version: 2, memberIds: [f.b, f.a, other] });
    const round = f.ask();
    await drain();
    f.finish(f.deliveryTask(round.id, f.a), "可以试");
    if (mode === "failed") f.finish(f.deliveryTask(round.id, other), "出错", "failed");
    if (mode === "left") f.mutate("update", { groupId, version: 2, memberIds: [f.b, f.a] });
    if (mode === "timeout") f.service.expireExternalDeliveries(-1);
    await drain();
    expect(f.objective(f.summary(round.id))).toContain(mode === "timeout" ? "缺席：dot" : "缺席：工程");
    f.finish(f.summary(round.id), "试一下");
    const next = f.again(f.history().messages.at(-1)!.id);
    expect(f.history().deliveries.filter(d => d.messageId === next.id).map(d => d.botId)).toEqual([f.a, f.b]);
  });

  it("does not open another round once the summary was assigned", async () => {
    const f = discussion(), round = f.ask({ mentions: [f.a] });
    await drain();
    f.finish(f.deliveryTask(round.id, f.a), "可以试");
    await drain();
    f.finish(f.summary(round.id), "试一下");
    const closing = f.history().messages.at(-1)!.id;
    f.mutate("send", { groupId: f.groupId, quoteId: closing, content: "就按这个做", mentions: [f.c], assign: true });
    expect(() => f.again(closing)).toThrow(/已经有后续/);
  });

  it("transfers waiting summaries on retirement and keeps prior replies from departed speakers as context only", async () => {
    const f = discussion(), groupId = f.groupId, round = f.ask();
    await drain();
    f.finish(f.deliveryTask(round.id, f.c), "工程建议");
    f.service.retireLead(f.b);
    f.store.run("UPDATE bots SET status='archived' WHERE id=?", f.b);
    f.finish(f.deliveryTask(round.id, f.a), "研究建议");
    await drain();
    expect(f.history().deliveries.at(-1)).toMatchObject({ botId: f.a, stage: "summary" });
    f.finish(f.summary(round.id), "综合结论");
    f.mutate("update", { groupId, version: f.history().group.version, memberIds: [f.a] });
    const closing = f.history().messages.at(-1)!.id;
    expect(f.history().canDiscuss).toBe(false);
    expect(() => f.again(closing)).toThrow(/发言成员/);
    const newcomer = f.store.createBot("新成员");
    f.mutate("update", { groupId, version: f.history().group.version, memberIds: [f.a, newcomer] });
    expect(() => f.again(closing)).toThrow(/发言成员/);
    f.mutate("update", { groupId, version: f.history().group.version, memberIds: [f.a, newcomer], leadId: newcomer });
    const second = f.again(closing);
    await drain();
    expect(f.deliveryTask(second.id, f.c)).toBe("");
    expect(f.deliveryTask(second.id, newcomer)).toBe("");
    expect(f.objective(f.deliveryTask(second.id, f.a))).toContain("工程建议");
  });

  it("reopens a summary on retry after all failed and fences the old lead's late result", async () => {
    const f = discussion(), groupId = f.groupId, round = f.ask({ mentions: [f.a] });
    await drain();
    f.finish(f.deliveryTask(round.id, f.a), "失败", "failed");
    await drain();
    expect(f.history().deliveries.at(-1)?.status).toBe("stopped");
    f.mutate("retry", { groupId, messageId: round.id, deliveryId: f.history().deliveries[0].id });
    await drain();
    f.finish(f.deliveryTask(round.id, f.a), "有依据");
    await drain();
    const old = f.summary(round.id);
    f.mutate("update", { groupId, version: 2, memberIds: [f.c, f.a], leadId: f.c });
    f.finish(old, "迟到");
    await drain();
    expect(f.history().deliveries.at(-1)).toMatchObject({ botId: f.c, stage: "summary" });
    expect(f.summary(round.id)).not.toBe(old);
    f.finish(f.summary(round.id), "收到");
    expect(f.history().messages.filter(m => m.part === "summary").map(m => m.content)).toEqual(["收到"]);
  });

  it("refuses to retry a speaker who left, also when nobody can close the round", async () => {
    const f = discussion(), groupId = f.groupId, round = f.ask({ mentions: [f.a] });
    await drain();
    f.finish(f.deliveryTask(round.id, f.a), "失败", "failed");
    await drain();
    const retry = () => f.mutate("retry", { groupId, messageId: round.id, deliveryId: f.history().deliveries[0].id });
    f.mutate("update", { groupId, version: 2, memberIds: [f.b, f.c] });
    expect(retry).toThrow(/已离群/);
    f.mutate("update", { groupId, version: 3, memberIds: [] });
    expect(retry).toThrow(/已离群/);
    expect(f.history().deliveries.map(d => d.status)).toEqual(["failed", "stopped"]);
  });

  it.each(["stop", "archive"])("does not resume after %s", async action => {
    const f = discussion(), groupId = f.groupId, round = f.ask();
    await drain();
    f.finish(f.deliveryTask(round.id, f.a), "可以试");
    if (action === "stop") f.mutate("stop", { groupId, messageId: round.id });
    else f.mutate("update", { groupId, version: 2, archived: true });
    f.finish(f.deliveryTask(round.id, f.c), "迟到");
    f.service.recover();
    await drain();
    expect(f.history().deliveries.map(d => d.status)).toEqual(["done", "stopped", "stopped"]);
    expect(f.history().messages.map(m => m.content)).toEqual(["试试周报？", "可以试"]);
  });
});

describe("native group routing", () => {
  it("serializes a pair across recovery, isolates other pairs and gives retries fresh task IDs", async () => {
    const f = fixture();
    const first = f.send("第一条"), second = f.send("第二条"), third = f.send("第三条");
    const other = f.send("另一位", [f.a]);
    await drain();
    const original = f.deliveryTask(first.id, f.b);
    expect(original).toBeTruthy();
    expect(f.deliveryTask(other.id, f.a)).toBeTruthy();
    expect(f.deliveryTask(second.id, f.b)).toBe("");
    expect(taskAudience(f.store, original)).toBe("private");
    const task = (key: string) => f.store.get("SELECT conversation_id,objective FROM tasks WHERE id=?", key)!;
    f.finish(original, "第一次回答");
    f.service.recover();
    await drain();
    const next = f.deliveryTask(second.id, f.b);
    expect(task(next).conversation_id).toBe(task(original).conversation_id);
    expect(task(next).objective).not.toMatch(/第一条|第一次回答/);
    expect(f.deliveryTask(third.id, f.b)).toBe("");
    f.finish(next, "暂不可用", "failed");
    const deliveryId = f.history().deliveries.find(d => d.messageId === second.id)!.id;
    f.mutate("retry", { groupId: f.groupId, messageId: second.id, deliveryId });
    await drain();
    const retry = f.deliveryTask(second.id, f.b);
    expect(retry).not.toBe(next);
    expect(task(retry).conversation_id).toBe(task(original).conversation_id);
    f.finish(retry, "重试成功");
    await drain();
    expect(f.deliveryTask(third.id, f.b)).toBeTruthy();
  });

  it.each([true, false])("records one owner-only dispatch decision (%s) and resumes once per root", async allow => {
    const f = fixture(), groupId = f.groupId, external = f.external("dot");
    f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, external] });
    const root = f.send("请开发", [f.b, f.a]);
    await drain();
    const lead = f.deliveryTask(root.id, f.b), member = f.deliveryTask(root.id, f.a);
    const check = (task: string, action = "cli.start") => f.service.checkToolScope(task, action, { team: true });
    expect(taskAudience(f.store, lead)).toBe("public");
    for (const action of ["cli.start", "cli.send", "cli.read", "cli.list", "cli.status", "cli.review", "cli.interrupt", "cli.approve"])
      expect(() => check(member, action)).toThrow(/负责助手/);
    expect(() => check(lead, "memory.read")).toThrow();
    expect(() => check(lead)).toThrow(/等主人确认/);
    expect(() => check(lead)).toThrow(/等主人确认/);
    expect(f.history().dispatchConsent).toEqual({ botId: f.b, externalIds: [external] });
    const actor = { ...f.actor, bot: external };
    expect(f.service.handle("history", { groupId }, actor)).not.toHaveProperty("dispatchConsent");
    expect(() => f.service.handle("dispatch-consent", { groupId, allow }, actor)).toThrow();
    for (let i = 0; i < 2; i++) f.service.handle("dispatch-consent", { groupId, allow }, f.actor);
    expect(f.history().dispatchConsent).toBeUndefined();
    f.finish(lead, "等待确认");
    await drain();
    const rows = f.store.all(`SELECT t.id,t.objective FROM tasks t JOIN group_deliveries d ON t.id=d.task_id
      WHERE d.stage LIKE 'consent:%' AND d.root_id=?`, root.rootId);
    expect(rows).toHaveLength(1);
    expect(rows[0].objective).toContain(allow ? "已允许" : "文字方式");
    const resumed = String(rows[0].id);
    if (allow) expect(() => check(resumed)).not.toThrow();
    else expect(() => check(resumed)).toThrow(/文字方式/);
    f.mutate("update", { groupId, version: 2, memberIds: [f.b, external, f.external("grok")] });
    expect(() => check(resumed)).toThrow(allow ? /等主人确认/ : /文字方式/);
    // With every outside Bot gone nobody else reads the group, so an earlier refusal no longer applies.
    f.mutate("update", { groupId, version: 3, memberIds: [f.b, f.a] });
    expect(() => check(resumed)).not.toThrow();
  });

  it.each([true, false])("cleans a dispatch conclusion only where outside Bots read the group (%s)", async outside => {
    const f = fixture(), groupId = f.groupId;
    if (outside) f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, f.external("dot")] });
    f.store.insert("group_cli_sessions", { session_key: "device:codex:session", group_id: groupId });
    const root = f.send("请开发", [f.b]);
    await drain();
    const raw = "限流已完成，改了 /Users/张三/项目/limit.ts。git diff /repo";
    f.finish(f.deliveryTask(root.id, f.b), raw);
    expect(f.history().messages.at(-1)?.content).toBe(outside ? "限流已完成，改了 limit.ts。" : raw);
  });

  it("does not authorize dispatch from a private Bot's group.send root", async () => {
    const f = fixture();
    const source = f.store.accept(f.store.createConversation(f.a), "转发", randomUUID());
    const sent = f.tool("send", f.a, source, { groupId: f.groupId, content: "请派活", mentions: [f.b] });
    await drain();
    expect(() => f.service.checkToolScope(f.deliveryTask(sent.id, f.b), "cli.start", {})).toThrow(/主人在本群/);
  });

  it("preserves the owner's root and distinguishes a direct external request from authorization", async () => {
    const f = fixture(), groupId = f.groupId, external = f.external("dot");
    f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, external] });
    const root = f.send("先看看方案", [external]);
    await drain();
    const reply = f.service.externalSend(external, groupId, { opKey: randomUUID(), content: "直接动手", mentions: [f.b] });
    await drain();
    const task = f.deliveryTask(reply.id, f.b);
    expect(reply.rootId).toBe(root.rootId);
    expect(f.service.prompt(task)).toContain("本次由 Bot 消息触发");
    expect(f.service.prompt(task)).toContain(root.id);
    expect(() => f.service.checkToolScope(task, "cli.start", {})).toThrow(/等主人确认/);
    f.mutate("stop", { groupId, messageId: root.id });
    expect(f.history().dispatchConsent).toBeUndefined();
    expect(() => f.service.handle("dispatch-consent", { groupId, allow: true }, f.actor)).toThrow(/没有待确认/);
  });

  it("selects the first local Bot in submitted order and replaces inaccessible leads", () => {
    const f = fixture(), ext = f.external("dot");
    const members = [ext, ...[f.a, f.b].sort().reverse()];
    const groupId = f.mutate("create", { name: "合成群", memberIds: members }).id;
    const view = () => f.service.handle("get", { groupId }, f.actor) as PersonalGroup;
    expect(view()).toMatchObject({ memberIds: members, leadId: members[1] });
    expect(() => f.mutate("update", { groupId, version: 1, leadId: "unknown" })).toThrow();
    expect(() => f.mutate("create", { name: "错误", memberIds: [f.a], leadId: f.b })).toThrow();
    f.mutate("update", { groupId, version: 1, leadId: members[2] });
    expect(view().leadId).toBe(members[2]);
    f.store.run("UPDATE bots SET status='archived' WHERE id=?", members[2]);
    expect(view().leadId).toBe(members[1]);
    expect(f.store.get("SELECT lead_bot_id FROM native_groups WHERE id=?", groupId)?.lead_bot_id).toBe(members[1]);
    f.store.run("UPDATE bots SET status='deleted' WHERE id=?", members[1]);
    expect(view().leadId).toBe(ext);
    f.mutate("update", { groupId, version: view().version, memberIds: [] });
    expect(view().leadId).toBeNull();
    f.mutate("send", { groupId, content: "记录" });
    expect(f.service.handle("history", { groupId }, f.actor)).toMatchObject({ deliveries: [], manualOnly: true });
  });

  it("routes immediately to the lead, a quoted member, or explicit targets in priority order", async () => {
    const f = fixture(), groupId = f.groupId;
    const first = f.send("@研究 先核对");
    expect(f.history()).toMatchObject({ manualOnly: false, group: { leadId: f.b },
      messages: [{ route: "selected", createdAt: expect.any(Number) }], deliveries: [{ botId: f.b }] });
    const explicit = f.send("研究回答", [f.a, f.a]);
    await drain();
    f.finish(f.deliveryTask(explicit.id, f.a), "原答复");
    const quoteId = f.history().messages.at(-1)!.id;
    f.mutate("send", { groupId, content: "补充", quoteId });
    f.mutate("send", { groupId, content: "请写作", quoteId, mentions: [f.b] });
    f.mutate("update", { groupId, memberIds: [f.b], version: 1 });
    f.mutate("send", { groupId, content: "已经离群", quoteId });
    expect(f.history().deliveries.map((d) => d.botId)).toEqual([f.b, f.a, f.a, f.b, f.b]);
    expect(() => f.mutate("mention", { groupId, messageId: first.id, mentions: [f.b] })).toThrow();
  });

  it("lets a bot manage its own group, replays receipts and fences removed members and stale versions", () => {
    const f = fixture();
    const conversation = f.store.createConversation(f.a);
    const task = f.store.accept(conversation, "建一个群", randomUUID());
    const create = randomUUID(),
      fields = { name: "编辑组", memberIds: [f.b] };
    const groupId = f.tool("create", f.a, task, fields, create).id;
    expect(f.tool("create", f.a, task, fields, create).id).toBe(groupId);
    const detail = () => f.service.handle("get", { groupId }, f.actor) as PersonalGroup;
    expect(detail().managerIds).toEqual([f.a]);
    expect(detail().leadId).toBe(f.a);
    expect(() =>
      f.service.handle(
        "update",
        { groupId, name: "越权", version: 1, clientId: randomUUID() },
        { ...f.actor, bot: f.b },
      ),
    ).toThrow();
    f.tool("update", f.a, task, { groupId, version: 1, name: "周刊", memberIds: [f.a] });
    expect(() => f.tool("update", f.a, task, { groupId, version: 1, name: "旧客户端" })).toThrow();
    expect(() => f.service.handle("history", { groupId }, { ...f.actor, bot: f.b })).toThrow();
    const deletion = randomUUID(),
      version = detail().version;
    expect(f.tool("delete", f.a, task, { groupId, version }, deletion).id).toBe(groupId);
    expect(f.tool("delete", f.a, task, { groupId, version }, deletion).id).toBe(groupId);
    expect(detail).toThrow();
  });

  it("allows three handoffs per direction, one escalation per root and no self or duplicate deliveries", async () => {
    const f = fixture(), groupId = f.groupId, peer = f.store.createBot("同伴");
    f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, peer] });
    const root = f.send("开始", [f.a]);
    await drain();
    const task = f.deliveryTask(root.id, f.a);
    const send = () => f.tool("send", f.a, task, { groupId, content: "拟稿", mentions: [f.a, peer, peer] });
    for (let i = 0; i < 5; i++) send();
    expect(f.history().deliveries.map(d => d.botId)).toEqual([f.a, peer, peer, peer, f.b]);
    expect(f.history().messages.slice(-2).every(m => m.note.includes("3 次"))).toBe(true);
    expect(f.history().deliveries.at(-1)?.stage).toBe("fallback");
    f.mutate("stop", { groupId, messageId: root.id });
    expect(send).toThrow();
    expect(f.history().deliveries.every((d) => d.status === "stopped")).toBe(true);
  });

  it("shares twenty slots across branches and reports exhausted returns and handoffs", async () => {
    const f = fixture(), groupId = f.groupId;
    const peers = Array.from({ length: 20 }, (_, i) => f.store.createBot("同伴" + i));
    f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, ...peers] });
    const root = f.send("开始");
    await drain();
    const task = f.deliveryTask(root.id, f.b);
    const ask = (mentions: string[]) => f.tool("send", f.b, task, { groupId, content: "分工", mentions });
    const first = ask([f.a]);
    ask(peers);
    await drain();
    const member = f.deliveryTask(first.id, f.a);
    f.finish(member, "已完成");
    await drain();
    expect(f.store.get("SELECT used FROM group_roots WHERE id=?", root.rootId)?.used).toBe(20);
    expect(f.history().messages.slice(1, 3).every(m => m.note.includes("上限"))).toBe(true);
    expect(f.history().deliveries.some(d => ["return", "fallback"].includes(d.stage))).toBe(false);
    f.tool("send", peers[0], f.deliveryTask(f.history().messages[2].id, peers[0]), {
      groupId, content: "再分工", mentions: [f.a],
    });
    expect(f.history().deliveries.at(-1)).toMatchObject({ botId: f.b, stage: "fallback" });
  });

  it("waits for every branch and returns answers and failure details once, even across retry and recovery", async () => {
    const f = fixture(), groupId = f.groupId, peer = f.store.createBot("同伴");
    f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, peer] });
    const root = f.send("用户的目标");
    await drain();
    const task = f.deliveryTask(root.id, f.b);
    const request = f.tool("send", f.b, task, { groupId, content: "分工", mentions: [f.a, peer] });
    f.finish(task, "无需重复");
    await drain();
    f.finish(f.deliveryTask(request.id, f.a), "完成资料核对");
    await drain();
    expect(f.deliveryTask(request.id, f.b)).toBe("");
    const failed = f.deliveryTask(request.id, peer);
    f.finish(failed, "服务暂不可用", "failed");
    f.service.recover();
    await drain();
    const returned = f.deliveryTask(request.id, f.b);
    const objective = f.store.get("SELECT objective FROM tasks WHERE id=?", returned)?.objective;
    expect(objective).toContain("完成资料核对");
    expect(objective).toContain("服务暂不可用");
    const deliveryId = f.history().deliveries.find(d => d.botId === peer)!.id;
    f.mutate("retry", { groupId, messageId: request.id, deliveryId });
    await drain();
    f.finish(f.deliveryTask(request.id, peer), "重试成功");
    f.service.recover();
    await drain();
    expect(f.history().deliveries.filter(d => d.stage === "return")).toHaveLength(1);
    expect(f.store.get("SELECT used FROM group_roots WHERE id=?", root.rootId)?.used).toBe(3);
  });

  it("brings a write, review, fix and re-review chain back to the lead once nobody names a next owner", async () => {
    const f = fixture(), groupId = f.groupId, reviewer = f.store.createBot("审查");
    f.mutate("update", { groupId, version: 1, memberIds: [f.b, f.a, reviewer] });
    const running = () => f.store.all("SELECT * FROM group_deliveries WHERE status='running'");
    f.send("做登录限流");
    const steps: Array<[string, string, string[]]> = [
      [f.b, "请实现", [f.a]], [f.a, "请审查", [reviewer]], [reviewer, "有 2 个问题", [f.a]],
      [f.a, "请复审", [reviewer]], [reviewer, "通过", []], [f.b, "交付", []],
    ];
    for (const [bot, content, mentions] of steps) {
      await drain();
      expect(running().map(d => d.bot_id)).toEqual([bot]);
      const task = String(running()[0]!.task_id);
      if (mentions.length) f.tool("send", bot, task, { groupId, content, mentions });
      f.finish(task, content);
    }
    await drain();
    expect(running()).toHaveLength(0);
    expect(f.history().deliveries.filter(d => d.stage === "return").map(d => d.botId)).toEqual([f.b]);
    expect(f.history().messages.at(-1)?.content).toBe("交付");
  });

  it.each(["forward", "archive", "stop", "stop-one", "discussion"])("handles %s during a handoff", async mode => {
    const f = fixture(), groupId = f.groupId;
    const root = mode === "discussion"
      ? f.mutate("send", { groupId, content: "讨论", mentions: [f.b], summaryBotId: f.a }) : f.send("开始");
    await drain();
    const task = f.deliveryTask(root.id, f.b);
    const request = f.tool("send", f.b, task, { groupId, content: "核对", mentions: [f.a] });
    await drain();
    const member = f.deliveryTask(request.id, f.a);
    if (mode === "forward") f.tool("send", f.a, member, { groupId, content: "请复核", mentions: [f.b] });
    if (mode === "archive") f.mutate("update", { groupId, version: 1, archived: true });
    if (mode === "stop") f.mutate("stop", { groupId, messageId: root.id });
    if (mode === "stop-one") f.mutate("stop", { groupId, messageId: request.id, deliveryId: f.history().deliveries.at(-1)!.id });
    f.finish(member, "核对完成");
    f.service.recover();
    await drain();
    expect(f.history().deliveries.filter(d => d.stage === "return")).toHaveLength(mode === "stop-one" ? 1 : 0);
  });

  it("persists a shared rule default, preserves explicit overrides and erases only the group's execution copies", async () => {
    const f = fixture();
    f.mutate("update-defaults", { version: 1, rules: { instructions: "默认研究分工" } });
    expect(f.history().group.rules.instructions).toBe("默认研究分工");
    f.mutate("update", { groupId: f.groupId, version: 1, rules: { instructions: "群内独立分工" } });
    f.mutate("update-defaults", { version: 2, rules: { instructions: "新版默认分工" } });
    expect(f.history().group.rules.instructions).toBe("群内独立分工");
    const file = f.service.handle(
      "upload",
      { groupId: f.groupId, name: "访谈.txt", data: Buffer.from("仅在群内分享").toString("base64") },
      f.actor,
    ) as { id: string };
    const sent = f.mutate("send", { groupId: f.groupId, content: "分析附件", fileIds: [file.id], mentions: [f.a] });
    await vi.waitFor(() => expect(f.deliveryTask(sent.id, f.a)).not.toBe(""));
    const groupTask = f.deliveryTask(sent.id, f.a);
    const privateTask = f.store.accept(f.store.createConversation(f.a), "私聊内容", randomUUID());
    f.mutate("delete", { groupId: f.groupId, version: 2 });
    expect(f.history).toThrow();
    expect(f.store.get("SELECT id FROM group_files WHERE id=?", file.id)).toBeUndefined();
    expect(f.store.get("SELECT objective FROM tasks WHERE id=?", groupTask)?.objective).toBe("[群已解散]");
    expect(f.store.get("SELECT objective FROM tasks WHERE id=?", privateTask)?.objective).toBe("私聊内容");
  });

  it("collects independent opinions once and lets the owner summarize only the completed ones", async () => {
    const f = fixture();
    const root = f.mutate("send", {
      groupId: f.groupId,
      content: "各给一份独立意见",
      mentions: [f.a, f.b],
      summaryBotId: f.a,
    });
    await vi.waitFor(() => expect(f.runtime.kick).toHaveBeenCalledTimes(2));
    const first = f.deliveryTask(root.id, f.a);
    f.store.run(
      "UPDATE tasks SET status='succeeded',result_summary='研究意见',ended_at=? WHERE id=?",
      Date.now(),
      first,
    );
    f.store.transaction(() => f.service.settle(first));
    const other = f.history().deliveries.find((d) => d.botId === f.b)!;
    f.mutate("stop", { groupId: f.groupId, messageId: root.id, deliveryId: other.id });
    f.mutate("summarize", { groupId: f.groupId, messageId: root.id });
    await vi.waitFor(() => expect(f.runtime.kick).toHaveBeenCalledTimes(3));
    const summary = f.store.get(
      "SELECT t.objective FROM group_deliveries d JOIN tasks t ON t.id=d.task_id WHERE d.stage='summary'",
    );
    expect(summary?.objective).toContain("研究意见");
    expect(f.history().messages.every(m => !m.discuss && !m.part)).toBe(true);
    f.service.recover();
    expect(f.history().deliveries.filter((d) => d.stage === "summary")).toHaveLength(1);
  });

  it("limits non-manager leads to invitations and fences history, old files and references on rejoin", async () => {
    const f = fixture(), groupId = f.groupId, bot = f.external("muse");
    const file = f.service.handle("upload", { groupId, name: "旧.txt", data: Buffer.from("旧资料").toString("base64") }, f.actor) as { id: string };
    const initial = f.mutate("send", { groupId, content: "旧消息", fileIds: [file.id] });
    await drain();
    const task = f.deliveryTask(initial.id, f.b);
    const invite = (fields: Record<string, unknown>) => f.tool("update", f.b, task, {
      groupId, version: 1, memberIds: [f.a, f.b, bot], ...fields,
    });
    for (const patch of [{ memberIds: [f.b, bot] }, { name: "新" }, { archived: true }, { rules: {} }, { leadId: bot }, { managerIds: [f.b] }])
      expect(() => invite(patch)).toThrow();
    invite({});
    const cursor = () => f.store.get("SELECT read_seq,joined_seq FROM external_bot_group_cursors WHERE bot_id=? AND group_id=?", bot, groupId);
    const seq = f.history().messages[0].seq;
    expect(cursor()).toEqual({ read_seq: seq, joined_seq: seq });
    const ext = { ...f.actor, bot };
    const history = () => f.service.handle("history", { groupId }, ext) as GroupHistory;
    expect(history().group.preview).toBe("");
    expect(() => f.service.handle("history", { groupId, through: initial.id }, ext)).toThrow();
    await expect(f.service.externalReadFile(bot, groupId, file.id, true)).rejects.toThrow();
    f.mutate("send", { groupId, content: "新消息", quoteId: initial.id });
    expect(history().messages).toMatchObject([{ content: "新消息", quoteId: null }]);
    f.mutate("update", { groupId, version: 2, memberIds: [f.a, f.b] });
    expect(cursor()).toBeUndefined();
    expect(history).toThrow();
    f.mutate("update", { groupId, version: 3, memberIds: [f.a, f.b, bot] });
    expect(history().messages).toEqual([]);
    expect(cursor()?.joined_seq).toBeGreaterThan(seq);
  });

  it("returns real external answers and named timeouts together and keeps delegation out of group tasks", async () => {
    const f = fixture(), groupId = f.groupId, dot = f.external("dot"), grok = f.external("grok");
    f.mutate("update", { groupId, version: 1, memberIds: [f.a, f.b, dot, grok], rules: { instructions: "分工示例" } });
    const root = f.send("请一起检查");
    await drain();
    const lead = f.deliveryTask(root.id, f.b);
    expect(f.service.prompt(lead)).toContain("分工示例");
    expect(f.service.prompt(lead)).toContain("定时查看");
    const prompt = f.service.prompt(lead) + commonToolPrompt(["cli.start", "cli.send", "device.exec", "agent.delegate"], "group");
    expect(prompt).toContain("cli.send");
    expect(prompt).toContain("主人本轮没有要求动手");
    expect(prompt).not.toContain("agent.delegate");
    expect(() => f.service.checkToolScope(lead, "agent.delegate", {})).toThrow();
    const request = f.tool("send", f.b, lead, { groupId, content: "分工", mentions: [dot, grok, f.a] });
    await drain();
    const peer = f.deliveryTask(request.id, f.a);
    expect(f.service.prompt(peer)).not.toContain("分工示例");
    f.finish(lead, "已分工");
    f.finish(peer, "本地结果");
    const reply = { opKey: randomUUID(), content: "外部结果" };
    f.service.externalSend(dot, groupId, reply);
    f.service.externalSend(dot, groupId, reply);
    f.service.expireExternalDeliveries(-1);
    await drain();
    const result = f.store.get("SELECT objective FROM tasks WHERE id=?", f.deliveryTask(request.id, f.b))?.objective;
    expect(result).toContain("外部结果");
    expect(result).toContain("grok · 外部 Bot 未回复");
    expect(f.history().messages.filter(m => m.senderId === dot)).toHaveLength(1);
    f.finish(f.deliveryTask(request.id, f.b), "已汇总");
    const next = f.send("另一个问题");
    await drain();
    const following = f.store.get("SELECT objective FROM tasks WHERE id=?", f.deliveryTask(next.id, f.b));
    expect(following?.objective).not.toMatch(/本地结果|外部结果/);
  });
});

it("migrates historical groups and cursors once and reopens a restored copy without replaying old work", () => {
  const root = mkdtempSync(path.join(tmpdir(), "nex-group-upgrade-"));
  const key = randomBytes(32);
  const restored = path.join(root, "copy");
  let store = new CoreStore(root, key, "fixture");
  try {
    // Restore the v127 shapes including the two constraints being replaced.
    store.db.exec(`PRAGMA foreign_keys=OFF;
      DROP TRIGGER group_external_join;
      DROP TRIGGER group_external_leave;
      DROP TRIGGER group_bot_inactive;
      DROP INDEX group_pending_returns;
      ALTER TABLE group_deliveries DROP COLUMN external_unread;
      ALTER TABLE group_messages DROP COLUMN return_pending;
      ALTER TABLE native_groups DROP COLUMN lead_bot_id;
      ALTER TABLE external_bot_group_cursors DROP COLUMN joined_seq;
      DROP TABLE external_bot_delegations;
      DROP TABLE group_handoffs;
      DROP TABLE group_roots;
      CREATE TABLE group_roots(id TEXT PRIMARY KEY, used INTEGER NOT NULL DEFAULT 0 CHECK(used BETWEEN 0 AND 8),
        stopped INTEGER NOT NULL DEFAULT 0, session_id TEXT NOT NULL) STRICT;
      CREATE TABLE group_handoffs(root_id TEXT NOT NULL REFERENCES group_roots(id), sender TEXT NOT NULL,
        recipient TEXT NOT NULL, PRIMARY KEY(root_id,sender,recipient)) STRICT;
      DELETE FROM schema_migrations WHERE version=128;
      PRAGMA foreign_keys=ON;`);
    const ext = store.createBot("外部"), local = store.createBot("本地");
    store.insert("external_bots", { bot_id: ext, platform: "muse", ...store.scope(), token_hash: hash(randomUUID()),
      created_at: Date.now(), updated_at: Date.now() });
    for (const group of ["mixed", "external", "empty"]) {
      store.insert("native_groups", { id: group, name: group, rules: "{}", updated_at: Date.now() });
      if (group !== "empty") store.insert("group_members", { group_id: group, bot_id: ext, position: 1 });
    }
    store.insert("group_members", { group_id: "mixed", bot_id: local, position: 2 });
    store.insert("external_bot_group_cursors", { group_id: "mixed", bot_id: ext, read_seq: 1 });
    store.insert("group_roots", { id: "root", used: 1, session_id: store.session });
    store.insert("group_handoffs", { root_id: "root", sender: local, recipient: ext });
    store.insert("group_messages", { id: "old", root_id: "root", group_id: "mixed", author: "我", content: "旧问题",
      route: "pending", snapshot: "{}", mentions: "[]", created_at: Date.now() });
    store.close();
    store = new CoreStore(root, key, "fixture");
    expect(store.get("SELECT lead_bot_id FROM native_groups WHERE id='mixed'")?.lead_bot_id).toBe(local);
    expect(store.get("SELECT lead_bot_id FROM native_groups WHERE id='external'")?.lead_bot_id).toBe(ext);
    expect(store.get("SELECT lead_bot_id FROM native_groups WHERE id='empty'")?.lead_bot_id).toBeNull();
    expect(store.get("SELECT read_seq,joined_seq FROM external_bot_group_cursors")).toEqual({ read_seq: 1, joined_seq: 0 });
    expect(store.get("SELECT route,snapshot FROM group_messages")).toEqual({ route: "manual", snapshot: null });
    store.insert("group_handoffs", { root_id: "root", sender: local, recipient: ext });
    store.run("UPDATE group_roots SET used=20");
    expect(() => store.run("UPDATE group_roots SET used=21")).toThrow();
    const migration = store.get("SELECT * FROM schema_migrations WHERE version=128");
    mkdirSync(restored);
    store.run("VACUUM INTO ?", path.join(restored, "core.db"));
    store.close();
    store = new CoreStore(restored, key, "fixture");
    expect(store.get("SELECT * FROM schema_migrations WHERE version=128")).toEqual(migration);
    expect(store.all("SELECT * FROM group_handoffs")).toHaveLength(2);
    expect(store.all("PRAGMA foreign_key_check")).toEqual([]);
    expect(store.get("PRAGMA foreign_keys")?.foreign_keys).toBe(1);
  } finally {
    store.close();
    rmSync(root, { recursive: true, force: true });
  }
});

it("upgrades 130 to 132 in place, keeps existing groups and dispatches, and rolls a failed step back whole", () => {
  const root = mkdtempSync(path.join(tmpdir(), "nex-group-upgrade-"));
  const key = randomBytes(32), at = Date.now();
  let store = new CoreStore(root, key, "fixture");
  const versions = () => store.all("SELECT version FROM schema_migrations WHERE version BETWEEN 130 AND 132 ORDER BY version").map(row => row.version);
  try {
    const bot = store.createBot("本地");
    store.insert("native_groups", { id: "g", name: "群", rules: "{}", lead_bot_id: bot, updated_at: at });
    store.insert("group_members", { group_id: "g", bot_id: bot, position: 1 });
    store.insert("group_roots", { id: "root", session_id: store.session });
    store.insert("group_messages", { id: "m", root_id: "root", group_id: "g", author: "我", content: "旧问题",
      route: "quiet", mentions: "[]", created_at: at });
    store.insert("group_deliveries", { id: "d", group_id: "g", root_id: "root", message_id: "m", bot_id: bot, stage: "reply", status: "done" });
    store.insert("bot_cli_dispatches", { id: "old", bot_id: bot, session_key: "dev:claude:s", title: "旧单",
      status: "accepted", sent_at: at, created_at: at, updated_at: at });
    store.insert("cli_team_runs", { id: "run", lead_key: "dev:claude:s", device_id: "dev", title: "旧协作", cwd: "/repo",
      status: "finished", limits_json: "{}", created_at: at, updated_at: at });
    store.insert("cli_team_workers", { id: "w", run_id: "run", name: "codex-1", engine: "codex", device_id: "dev", cwd: "/repo",
      permissions: "full", status: "stopped", created_at: at, updated_at: at });
    // Back to the shapes of 130. A leftover table makes the first attempt at 132 fail half-way.
    store.db.exec(`${undoGroupDispatch}
      DROP INDEX group_dispatch_history;
      ALTER TABLE bot_cli_dispatches DROP COLUMN group_id;
      ALTER TABLE bot_cli_dispatches DROP COLUMN group_root_id;
      ALTER TABLE bot_cli_dispatches DROP COLUMN group_message_id;
      DROP TABLE cli_team_reviews;
      DROP INDEX cli_team_mail_delivery;
      ALTER TABLE cli_team_workers DROP COLUMN review_replaced_by;
      ALTER TABLE cli_team_dispatches DROP COLUMN review_result;
      ALTER TABLE cli_team_mail DROP COLUMN delivery_request_id;
      DELETE FROM schema_migrations WHERE version=131;
      CREATE TABLE group_cli_sessions(leftover TEXT);`);
    expect(versions()).toEqual([130]);
    store.close();
    // The failed open keeps its handle, which would lock the folder on Windows.
    const exec = vi.spyOn(DatabaseSync.prototype, "exec");
    expect(() => new CoreStore(root, key, "fixture")).toThrow(/group_cli_sessions/);
    const failed = exec.mock.contexts[0] as DatabaseSync;
    exec.mockRestore();
    failed.close();
    const raw = new DatabaseSync(path.join(root, "core.db"));
    expect(raw.prepare("SELECT max(version) v FROM schema_migrations").get()?.v).toBe(131);
    expect(raw.prepare("SELECT 1 FROM sqlite_master WHERE name='group_conversations'").get()).toBeUndefined();
    expect(raw.prepare("SELECT 1 FROM pragma_table_info('native_groups') WHERE name='dispatch_consent'").get()).toBeUndefined();
    raw.exec("DROP TABLE group_cli_sessions");
    raw.close();

    store = new CoreStore(root, key, "fixture");
    expect(versions()).toEqual([130, 131, 132]);
    const applied = store.all("SELECT * FROM schema_migrations ORDER BY version");
    expect(store.get("SELECT name,lead_bot_id,dispatch_consent FROM native_groups")).toEqual({ name: "群", lead_bot_id: bot, dispatch_consent: null });
    expect(store.get("SELECT content FROM group_messages")?.content).toBe("旧问题");
    expect(store.get("SELECT status,attempt,dispatch_id FROM group_deliveries")).toEqual({ status: "done", attempt: 0, dispatch_id: null });
    expect(store.get("SELECT title,status,group_id FROM bot_cli_dispatches")).toEqual({ title: "旧单", status: "accepted", group_id: null });
    expect(store.get("SELECT name,review_replaced_by FROM cli_team_workers")).toEqual({ name: "codex-1", review_replaced_by: null });
    expect(store.all("SELECT * FROM cli_team_reviews")).toEqual([]);
    expect(store.all("SELECT * FROM group_cli_scope")).toEqual([]);
    expect(store.all("PRAGMA foreign_key_check")).toEqual([]);
    store.close();
    store = new CoreStore(root, key, "fixture");
    expect(store.all("SELECT * FROM schema_migrations ORDER BY version")).toEqual(applied);
  } finally {
    try { store.close(); } catch { /* Already closed when an upgrade failed. */ }
    rmSync(root, { recursive: true, force: true });
  }
});
