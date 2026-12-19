import { generateKeyPairSync, randomBytes, verify } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { CliAttentionView, CliRequestView, CliSessionView, ServerMessage } from "../../shared/cli-agents.ts";
import { apnsFromEnvironment, providerToken, type ApnsProvider, type ApnsRequest } from "./apns.ts";
import { ClientIdentity } from "./clients.ts";
import { createPersonalApp } from "./index.ts";
import { pushLine } from "./push.ts";
import { hash, id } from "./store.ts";

const cleanup: Array<() => void | Promise<void>> = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse()) await close(); });

const topic = "test.nexbot.ios";
const registration = {
  platform: "ios", token: "ab".repeat(32), environment: "sandbox", bundleId: topic,
  cliEnabled: true, replyBotIds: ["opted-in"],
};
const reply = { title: "测试", body: "完成", botID: "opted-in", kind: "reply" as const, event: "reply:1" };

async function fixture(provider?: ApnsProvider) {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-apns-"));
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  const app = await createPersonalApp({ dir, key: randomBytes(32), token: "synthetic-owner",
    identity: false, memoryRuntime: false, hostDevice: false, dictationProvider: null, apns: provider });
  cleanup.push(() => app.close());
  const clients = new ClientIdentity(app.store);
  const login = () => clients.login(clients.invite("iPhone").code, "iPhone");
  const client = login();
  const post = (action: string, body: object, bearer = client.token) => fetch(app.origin + "/api/client/push/" + action, {
    method: "POST", headers: { Authorization: "Bearer " + bearer, "Content-Type": "application/json" }, body: JSON.stringify(body),
  });
  const devices = () => app.store.all("SELECT * FROM apns_devices");
  return { app, client, login, post, devices, clients };
}

describe("APNs", () => {
  it("reassigns a token across accounts even when the old installation id is unavailable", async () => {
    const send = vi.fn(async () => ({ status: 200 }));
    const old = await fixture({ topic, send });
    const next = await fixture({ topic, send });
    next.app.push!.otherWorkspaces = () => [old.app.store];
    expect((await old.post("register", registration)).status).toBe(200);
    expect((await next.post("register", { ...registration, environment: "production" })).status).toBe(200);
    expect(old.devices()).toHaveLength(1);
    expect((await next.post("register", registration)).status).toBe(200);
    expect(old.devices()).toHaveLength(0);
    await old.app.push!.deliver(reply);
    expect(send).not.toHaveBeenCalled();
    await next.app.push!.deliver(reply);
    expect(send).toHaveBeenCalledTimes(1);
  });

  it("signs raw ES256 provider JWTs and reuses them for 50 minutes", () => {
    const { privateKey, publicKey } = generateKeyPairSync("ec", { namedCurve: "prime256v1" });
    const token = providerToken(privateKey, "kid", "team");
    const jwt = token(1000);
    const [header, claims, signature] = jwt.split(".");
    const decode = (part: string) => JSON.parse(Buffer.from(part, "base64url").toString());
    expect(decode(header)).toEqual({ alg: "ES256", kid: "kid" });
    expect(decode(claims)).toEqual({ iss: "team", iat: 1000 });
    expect(verify("sha256", Buffer.from(header + "." + claims), { key: publicKey, dsaEncoding: "ieee-p1363" }, Buffer.from(signature, "base64url"))).toBe(true);
    expect(token(3999)).toBe(jwt);
    expect(token(4000)).not.toBe(jwt);
  });

  it("has no sender or device writes without configuration", async () => {
    const { app, post, devices } = await fixture(apnsFromEnvironment({ NEXBOT_APNS_TOPIC: topic }));
    expect(app.push).toBeUndefined();
    expect(await (await post("register", registration)).json()).toEqual({ enabled: false });
    expect(devices()).toHaveLength(0);
  });

  it("requires a login, upserts the token, replaces rotations and unregisters only this session", async () => {
    const { app, post, devices, login, clients, client } = await fixture({ topic, send: vi.fn() });
    expect((await post("register", registration, "unknown")).status).toBe(401);
    expect((await post("register", { ...registration, bundleId: "other" })).status).toBe(400);
    expect((await post("register", registration)).status).toBe(200);
    const created = devices()[0].created_at;
    await post("register", { ...registration, cliEnabled: false });
    expect(devices()).toMatchObject([{ created_at: created, cli_enabled: 0 }]);
    await post("register", { ...registration, token: "cd".repeat(32) });
    expect(devices()).toHaveLength(1);
    expect(app.store.decrypt(String(devices()[0].token_ciphertext))).toBe("cd".repeat(32));
    await post("unregister", {}, login().token);
    expect(devices()).toHaveLength(1);
    await post("unregister", {});
    expect(devices()).toHaveLength(0);
    await post("register", registration);
    clients.revoke(client.sessionId);
    expect(devices()).toHaveLength(0);
  });

  it.each([{ status: 410 }, { status: 400, reason: "BadDeviceToken" }, { status: 400, reason: "Unregistered" }])("forgets invalid tokens %o", async result => {
    const { app, post, devices } = await fixture({ topic, send: async () => result });
    await post("register", registration);
    await app.push!.deliver(reply);
    expect(devices()).toHaveLength(0);
  });

  it("ignores a late 410 for a device that has registered again", async () => {
    let finish!: (value: { status: number }) => void;
    const send = vi.fn(() => new Promise<{ status: number }>(resolve => { finish = resolve; }));
    const { app, post, devices } = await fixture({ topic, send });
    await post("register", registration);
    const delivery = app.push!.deliver(reply);
    await vi.waitFor(() => expect(send).toHaveBeenCalledOnce());
    await post("register", registration);
    finish({ status: 410 });
    await delivery;
    expect(devices()).toHaveLength(1);
  });

  it("backs off after a transient failure without retrying", async () => {
    const send = vi.fn(async () => ({ status: 429, reason: "TooManyRequests" }));
    const { app, post, devices } = await fixture({ topic, send });
    await post("register", registration);
    await app.push!.deliver(reply);
    await app.push!.deliver({ ...reply, event: "reply:2" });
    expect(send).toHaveBeenCalledTimes(1);
    expect(devices()[0].last_error).toBe("TooManyRequests");
  });

  it("honors per-device switches, keeps approvals, and sends a committed reply only once", async () => {
    const sent: ApnsRequest[] = [];
    const { app, post, client } = await fixture({ topic, send: async request => { sent.push(request); return { status: 200 }; } });
    const botID = app.store.createBot("助手");
    await post("register", { ...registration, cliEnabled: false, replyBotIds: [botID] });
    await app.push!.deliver(reply);
    await app.push!.deliver({ event: "cli", cliSessionKey: "d:codex:s", title: "会话", body: "等你处理" });
    await app.push!.deliver({ ...reply, event: "approval:a", kind: "approval" });
    expect(sent).toHaveLength(1);
    const id = app.agents.publish(botID, "assistant", "message", "结果\n```code```\n完成", "answer:synthetic")!;
    await vi.waitFor(() => expect(sent).toHaveLength(2));
    app.push!.published(id);
    await Promise.resolve();
    expect(sent).toHaveLength(2);
    expect(JSON.parse(sent[1].payload)).toMatchObject({ botID, pushSession: client.sessionId, aps: { alert: { body: "结果 完成" } } });
    expect(Array.from(pushLine("😀".repeat(200), ""))).toHaveLength(140);
  });

  it("does not push replies or approvals originating inside external group topics", async () => {
    const sent: ApnsRequest[] = [];
    const { app, post } = await fixture({ topic, send: async request => { sent.push(request); return { status: 200 }; } });
    app.store.saveConfig({ provider: "openai", endpoint: "https://fixture.invalid/v1", model: "fake", apiKey: "synthetic" });
    const botID = app.store.createBot("开发专家");
    const peerBotID = app.store.createBot("协作专家");
    await post("register", { ...registration, cliEnabled: false, replyBotIds: [botID, peerBotID] });
    const groupTopic = app.agents.createTopic(botID, {
      title: "群聊话题",
      audience: "public",
      sourceContext: { channel: "feishu", chatType: "group", chatId: "oc_feedback", chatName: "反馈群", inline: true },
    });
    app.agents.publish(botID, "assistant", "message", "群聊回复不应推送", "answer:group-1", null, null, undefined, groupTopic.conversationId);
    // Cross-bot delegated reply inside Bot A's external group must also stay silent.
    app.agents.publish(peerBotID, "assistant", "message", "跨 Bot 群聊回复不应推送", "answer:group-peer-1", null, null, undefined, groupTopic.conversationId);

    const makePendingApproval = (conversationId: string, targetBotID: string) => {
      const taskId = app.store.accept(conversationId, "触发审批", `ap-${id()}`, app.store.session);
      const runtimeId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", conversationId)!.id);
      const conn = app.store.defaultConnection()!;
      const runId = id(), callId = id(), approvalId = id(), args = JSON.stringify({ action: "skill.delete" }), digest = hash(args);
      const scope = { ...app.store.scope(), task_id: taskId, conversation_id: conversationId, bot_id: targetBotID, runtime_session_id: runtimeId };
      app.store.insert("task_runs", { ...scope, id: runId, run_no: 1, worker_instance_id: "fixture", model_connection_id: conn.id, model_connection_version: conn.version, model_id: "fake", status: "active", started_at: Date.now() });
      app.store.insert("tool_calls", { ...scope, id: callId, run_id: runId, assistant_entry_id: id(), provider_tool_call_id: id(), tool_name: "skill.delete", tool_version: "1", target_kind: "memory", target_id: targetBotID, arguments_json: args, canonical_envelope: args, argument_hash: digest, status: "awaiting_approval", created_at: Date.now() });
      app.store.insert("approvals", { ...app.store.scope(), id: approvalId, tool_call_id: callId, argument_hash: digest, bot_policy_version: app.store.get("SELECT version FROM bot_policies WHERE bot_id=?", targetBotID)!.version, status: "pending", created_at: Date.now(), expires_at: Date.now() + 60_000 });
      return callId;
    };

    const groupApprovalCallId = makePendingApproval(groupTopic.conversationId, botID);
    app.push!.approval(groupApprovalCallId);

    // Cross-bot delegated child conversation inside Bot A's external group must stay silent
    // and expose root_bot_id / root_conversation_id / external_group in state().
    const delegatedChildConv = app.store.createConversation(peerBotID, "跨 Bot 群内委派");
    app.store.run("INSERT OR IGNORE INTO agent_topic_children VALUES(?,?)", delegatedChildConv, groupTopic.conversationId);
    const delegatedApprovalCallId = makePendingApproval(delegatedChildConv, peerBotID);
    app.push!.approval(delegatedApprovalCallId);

    const privateTopic = app.agents.createTopic(botID, {
      title: "私人话题",
      audience: "private",
      sourceContext: { channel: "nexbot" },
    });
    const privateApprovalCallId = makePendingApproval(privateTopic.conversationId, botID);
    app.push!.approval(privateApprovalCallId);
    app.agents.publish(botID, "assistant", "message", "私密话题回复照常推送", "answer:private-1", null, null, undefined, privateTopic.conversationId);

    const snapshot = app.store.state();
    const snapshotApprovals = snapshot.approvals;
    expect(snapshotApprovals.find((row) => row.call_id === groupApprovalCallId)).toEqual(expect.objectContaining({
      bot_id: botID,
      root_bot_id: botID,
      root_conversation_id: groupTopic.conversationId,
      external_group: 1,
    }));
    expect(snapshotApprovals.find((row) => row.call_id === delegatedApprovalCallId)).toEqual(expect.objectContaining({
      bot_id: peerBotID,
      root_bot_id: botID,
      root_conversation_id: groupTopic.conversationId,
      external_group: 1,
    }));
    expect(snapshotApprovals.find((row) => row.call_id === privateApprovalCallId)).toEqual(expect.objectContaining({
      bot_id: botID,
      root_bot_id: botID,
      external_group: 0,
    }));
    expect(snapshot.tasks.find((row) => row.conversation_id === delegatedChildConv)).toEqual(expect.objectContaining({
      bot_id: peerBotID,
      root_conversation_id: groupTopic.conversationId,
      external_group: 1,
    }));

    await vi.waitFor(() => expect(sent).toHaveLength(2));
    expect(sent.map((req) => JSON.parse(req.payload))).toEqual(expect.arrayContaining([
      expect.objectContaining({ botID, kind: "approval" }),
      expect.objectContaining({ botID, kind: "reply", aps: expect.objectContaining({ alert: expect.objectContaining({ body: "私密话题回复照常推送" }) }) }),
    ]));
  });

  it("skips the initial snapshot and deduplicates waiting, repeated cards and unchanged attention", async () => {
    const sent: ApnsRequest[] = [];
    const { app, post } = await fixture({ topic, send: async request => { sent.push(request); return { status: 200 }; } });
    await post("register", registration);
    const key = "d:codex:s";
    const session: CliSessionView = { key, title: "会话", deviceId: "d", engine: "codex", nativeId: "s",
      cwd: "/", configDir: "/", state: "waiting", hidden: false, online: true, lastActivityAt: 1 };
    const card: CliRequestView = { key, id: "1", kind: "permission", tool: "tool", summary: "确认", createdAt: 1, expiresAt: Date.now() + 5000 };
    const view: CliAttentionView = { key, phase: "needs_you", counted: true, rank: 10, since: 1 };
    let cards: CliRequestView[] = [];
    let requests!: (message: ServerMessage) => void;
    let update!: (snapshot: { sessions: CliAttentionView[]; needsYou: number; unread: number }) => void;
    const snapshot = (sessions: CliAttentionView[]) => ({ sessions, needsYou: sessions.length, unread: 0 });
    app.push!.observe({
      session: () => session, requests: () => cards, onRequests: fn => { requests = fn; return () => {}; },
    }, { snapshot: () => snapshot([view]), onChange: fn => { update = fn; return () => {}; } });
    update(snapshot([view]));
    update(snapshot([]));
    update(snapshot([{ ...view, since: 4 }]));
    update(snapshot([]));
    cards = [card];
    requests({ type: "requests", key, requests: cards });
    update(snapshot([view]));
    requests({ type: "requests", key, requests: cards });
    cards = [...cards, { ...card, id: "2", kind: "secret-fill" }];
    requests({ type: "requests", key, requests: cards });
    update(snapshot([{ ...view, phase: "decide", since: 2 }]));
    update(snapshot([{ ...view, phase: "error", since: 3 }]));
    update(snapshot([{ ...view, phase: "error", since: 3 }]));
    await vi.waitFor(() => expect(sent).toHaveLength(5));
    expect(new Set(sent.map(r => r.collapseId)).size).toBe(1);
    expect(sent.map(r => JSON.parse(r.payload).aps.alert.body)).toEqual(["等你处理", "tool 确认", "请填写密钥", "派活待你决定", "会话出错"]);
  });
});
