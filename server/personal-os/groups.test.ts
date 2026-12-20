import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CoreStore } from "./store.ts";
import { flushDeciderLog } from "../decider/log.ts";
import { GroupChats } from "./groups.ts";
import { judgeGroup, type GroupJudge, type GroupVerdict } from "./group-routing.ts";
import { defaultGroupRules, type GroupHistory, type PersonalGroup } from "../../shared/personal-groups.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const close of cleanups.splice(0)) await close();
});

function fixture(judge: GroupJudge = async () => ({ route: "quiet" })) {
  const root = mkdtempSync(path.join(tmpdir(), "nex-group-fixture-"));
  const store = new CoreStore(root, randomBytes(32), "fixture-owner");
  const runtime = { kick: vi.fn(), cancel: vi.fn(), resume: vi.fn() };
  const service = new GroupChats(store, runtime, () => {}, judge);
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
  return { service, store, runtime, actor, groupId, history, mutate, send, tool, deliveryTask, a, b };
}

describe("native group routing", () => {
  it("keeps rules and candidates fixed per message and ignores a late verdict after an explicit mention", async () => {
    const decisions: Array<(value: GroupVerdict) => void> = [];
    const judge = vi.fn<GroupJudge>(() => new Promise((resolve) => decisions.push(resolve)));
    const f = fixture(judge);
    const original = f.send("核对访谈材料");
    await vi.waitFor(() => expect(decisions).toHaveLength(1));
    f.mutate("update", { groupId: f.groupId, version: 1, rules: { instructions: "交给写作" } });
    f.mutate("mention", { groupId: f.groupId, messageId: original.id, mentions: [f.a, f.a] });
    decisions[0]({ route: "selected", botId: f.b });
    const next = f.send("核对访谈材料");
    await vi.waitFor(() => expect(decisions).toHaveLength(2));
    expect(judge.mock.calls.map(([snapshot]) => snapshot.rules.instructions)).toEqual(["", "交给写作"]);
    decisions[1]({ route: "selected", botId: f.b });
    await vi.waitFor(() =>
      expect(f.history().deliveries.map((d) => [d.messageId, d.botId])).toEqual([
        [original.id, f.a],
        [next.id, f.b],
      ]),
    );
    f.send("直接点名", [f.a]);
    expect(judge).toHaveBeenCalledTimes(2);
  });

  it("falls back to explicit mentions for a single member, quoted replies and body text", async () => {
    const f = fixture(async () => {
      throw new Error("synthetic outage");
    });
    f.mutate("update", { groupId: f.groupId, version: 1, memberIds: [f.a] });
    const first = f.send("研究，帮我分析");
    await vi.waitFor(() => expect(f.history().messages[0].route).toBe("manual"));
    f.mutate("send", { groupId: f.groupId, content: "@研究 那第二点呢", quoteId: first.id });
    expect(f.history().manualOnly).toBe(true);
    expect(f.history().deliveries).toHaveLength(0);
    f.mutate("mention", { groupId: f.groupId, messageId: first.id, mentions: [f.a, f.a] });
    expect(f.history().deliveries.map((d) => d.botId)).toEqual([f.a]);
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

  it("permits A → B → A, deduplicates each edge and shares the eight-delivery budget across branches", async () => {
    const f = fixture();
    const peers = Array.from({ length: 8 }, (_, i) => f.store.createBot("同伴" + i));
    f.mutate("update", { groupId: f.groupId, version: 1, memberIds: [f.a, f.b, ...peers] });
    const root = f.send("开始", [f.a]);
    await vi.waitFor(() => expect(f.deliveryTask(root.id, f.a)).not.toBe(""));
    const taskA = f.deliveryTask(root.id, f.a);
    const fromA = f.tool("send", f.a, taskA, { groupId: f.groupId, content: "拟稿", mentions: [f.a, f.b, f.b] });
    await vi.waitFor(() => expect(f.deliveryTask(fromA.id, f.b)).not.toBe(""));
    const fromB = f.tool("send", f.b, f.deliveryTask(fromA.id, f.b), {
      groupId: f.groupId,
      content: "复核",
      mentions: [f.a],
    });
    await vi.waitFor(() => expect(f.deliveryTask(fromB.id, f.a)).not.toBe(""));
    f.tool("send", f.a, f.deliveryTask(fromB.id, f.a), {
      groupId: f.groupId,
      content: "再分配",
      mentions: [f.b, ...peers],
    });
    expect(f.store.get("SELECT used FROM group_roots WHERE id=?", root.rootId)?.used).toBe(8);
    expect(f.store.get("SELECT COUNT(*) n FROM group_handoffs WHERE root_id=?", root.rootId)?.n).toBe(8);
    f.mutate("stop", { groupId: f.groupId, messageId: root.id });
    expect(() => f.tool("send", f.a, taskA, { groupId: f.groupId, content: "迟到", mentions: [f.b] })).toThrow();
    expect(f.history().deliveries.every((d) => d.status === "stopped")).toBe(true);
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
    f.service.recover();
    expect(f.history().deliveries.filter((d) => d.stage === "summary")).toHaveLength(1);
  });

  it("distinguishes quiet, ambiguous, selected and invalid Jev results", async () => {
    const members = ["a", "b"].map((id) => ({ id, name: id, duties: "" }));
    const { store } = fixture();
    const request = vi.fn<typeof fetch>();
    vi.stubGlobal("fetch", request);
    vi.stubEnv("TYPESAFE_API_KEY", "group-fixture");
    vi.stubEnv("TYPESAFE_JEV_PROXY", "");
    vi.stubEnv("NEX_TRANSLATION_JEV_PROXY", "");
    cleanups.unshift(() => { vi.unstubAllEnvs(); vi.unstubAllGlobals(); }, () => flushDeciderLog(store.dir));
    const verdict = (noul: number, probabilities: Record<string, number>) => {
      request.mockResolvedValueOnce(Response.json({ answers: {
        addressed: { type: "noul", noul }, recipient: { type: "choice", choice: "a", probabilities },
      } }));
      return judgeGroup(store, { version: 1, defaultsVersion: 1, rules: defaultGroupRules, members,
        groupName: "mock", recent: [], quote: null, message: "example" }, new AbortController().signal);
    };
    expect((await verdict(0.1, { a: 0.8, b: 0.2 })).route).toBe("quiet");
    expect((await verdict(0.9, { a: 0.55, b: 0.45 })).route).toBe("choose");
    expect(await verdict(0.9, { a: 0.81, b: 0.19 })).toEqual({ route: "selected", botId: "a" });
    await expect(verdict(1, { a: 1, outsider: 0 })).rejects.toThrow("malformed");
    vi.stubEnv("TYPESAFE_API_KEY", "rotated-fixture");
    await expect(verdict(1, { a: 0.9, b: 0.9 })).rejects.toThrow("malformed");
  });
});
