import { generateKeyPairSync, randomBytes, verify } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { apnsFromEnvironment, providerToken } from "./apns.ts";
import { ClientIdentity } from "./clients.ts";
import { createPersonalApp } from "./index.ts";
import { markMobileRoots } from "./cli-agents/mobile-notify.ts";
import { formatErrorLine, mobileDeviceSubtitle, mobileSessionTitle, notificationText, requestPreview } from "./notification-preview.ts";
import { activityState, botActivityItems } from "./live-activity.ts";
import { Vault } from "./vault.ts";
import { WorkspacePush, pushLine } from "./push.ts";
import { CoreStore, hash, id } from "./store.ts";
const cleanup = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse())
    await close(); });
const topic = "test.nexbot.ios";
const registration = {
    platform: "ios", token: "ab".repeat(32), environment: "sandbox", bundleId: topic,
    cliEnabled: true, replyBotIds: ["opted-in"],
};
const reply = { title: "测试", body: "完成", botID: "opted-in", kind: "reply", event: "reply:1" };
async function fixture(provider) {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-apns-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const app = await createPersonalApp({ dir, key: randomBytes(32), token: "synthetic-owner",
        identity: false, memoryRuntime: false, hostDevice: false, dictationProvider: null, apns: provider });
    cleanup.push(() => app.close());
    const clients = new ClientIdentity(app.store);
    const login = () => clients.login(clients.invite("iPhone").code, "iPhone");
    const client = login();
    const post = (action, body, bearer = client.token) => fetch(app.origin + "/api/client/push/" + action, {
        method: "POST", headers: { Authorization: "Bearer " + bearer, "Content-Type": "application/json" }, body: JSON.stringify(body),
    });
    const devices = () => app.store.all("SELECT * FROM apns_devices");
    return { app, client, login, post, devices, clients };
}
function isolatedPush() {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-push-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const store = new CoreStore(dir, randomBytes(32), "synthetic");
    cleanup.push(() => store.close());
    const clients = new ClientIdentity(store);
    const login = () => clients.login(clients.invite("iPhone").code, "iPhone");
    const sent = [];
    const push = new WorkspacePush(store, { topic, send: async (request) => {
            sent.push(request);
            return { status: 200 };
        } }, new Vault(store), async () => true);
    cleanup.push(() => push.close());
    return { push, sent, login, store };
}
describe("APNs", () => {
    it.each(["main", "preview"])("keeps both paste and activity schemas when upgrading %s migration 111", source => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-apns-upgrade-"));
        cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
        const key = randomBytes(32);
        let store = new CoreStore(dir, key, "synthetic");
        cleanup.push(() => store.close());
        const history = () => store.all("SELECT version,checksum FROM schema_migrations WHERE version BETWEEN 111 AND 113 ORDER BY version");
        const expected = history();
        if (source === "preview") {
            store.db.exec(`DROP TABLE cli_agent_pastes;
        DELETE FROM schema_migrations WHERE version IN (110,111);
        UPDATE schema_migrations SET version=version-2 WHERE version IN (112,113);`);
        }
        else {
            store.db.exec(`ALTER TABLE apns_devices DROP COLUMN activity_bot_enabled;
        ALTER TABLE apns_devices DROP COLUMN activity_hash;
        ALTER TABLE apns_devices DROP COLUMN activity_token;
        DELETE FROM schema_migrations WHERE version IN (112,113);
        INSERT INTO cli_agent_pastes(op_id,session_key,sent_at,layout) VALUES('prior','d:codex:s',1,'saved');`);
        }
        store.close();
        store = new CoreStore(dir, key, "synthetic");
        expect(history()).toEqual(expected);
        expect(store.get("SELECT layout FROM cli_agent_pastes WHERE op_id='prior'")?.layout).toBe(source === "main" ? "saved" : undefined);
        expect(store.all("SELECT activity_token,activity_hash,activity_bot_enabled,alerts_enabled,reply_all_bots,muted_bot_ids,activity_cli_enabled FROM apns_devices")).toEqual([]);
    });
    it("migrates legacy apns_devices rows in migration 114 without widening old scopes", () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-apns-m114-"));
        cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
        const key = randomBytes(32);
        let store = new CoreStore(dir, key, "synthetic");
        cleanup.push(() => store.close());
        const clients = new ClientIdentity(store);
        const cli = clients.login(clients.invite("Old iPhone").code, "Old iPhone");
        store.db.exec(`ALTER TABLE apns_devices DROP COLUMN appearance;
      ALTER TABLE apns_devices DROP COLUMN activity_cli_enabled;
      ALTER TABLE apns_devices DROP COLUMN muted_bot_ids;
      ALTER TABLE apns_devices DROP COLUMN reply_all_bots;
      ALTER TABLE apns_devices DROP COLUMN alerts_enabled;
      DELETE FROM schema_migrations WHERE version = 114;`);
        store.run(`INSERT INTO apns_devices(token_hash,token_ciphertext,workspace_id,owner_user_id,session_id,device_id,
      platform,environment,bundle_id,cli_enabled,reply_bot_ids,created_at,updated_at,activity_bot_enabled)
      VALUES(?,?,?,?,?,?,'ios','sandbox',?,1,'["only-one"]',1,1,0)`, hash("legacy-token"), store.encrypt("ab".repeat(32)), store.workspace, store.owner, cli.sessionId, "dev-legacy", topic);
        store.close();
        store = new CoreStore(dir, key, "synthetic");
        expect(store.get("SELECT appearance FROM apns_devices")?.appearance).toBe("system");
        const row = store.get("SELECT alerts_enabled,cli_enabled,reply_all_bots,reply_bot_ids,muted_bot_ids,activity_cli_enabled,activity_bot_enabled FROM apns_devices");
        expect(row).toEqual({
            alerts_enabled: 1,
            cli_enabled: 1,
            reply_all_bots: 0,
            reply_bot_ids: '["only-one"]',
            muted_bot_ids: "[]",
            activity_cli_enabled: 1,
            activity_bot_enabled: 0,
        });
    });
    it("reassigns a token across accounts even when the old installation id is unavailable", async () => {
        const send = vi.fn(async () => ({ status: 200 }));
        const old = await fixture({ topic, send });
        const next = await fixture({ topic, send });
        next.app.push.otherWorkspaces = () => [old.app.store];
        expect((await old.post("register", registration)).status).toBe(200);
        expect((await next.post("register", { ...registration, environment: "production" })).status).toBe(200);
        expect(old.devices()).toHaveLength(1);
        expect((await next.post("register", registration)).status).toBe(200);
        expect(old.devices()).toHaveLength(0);
        await old.app.push.deliver(reply);
        expect(send).not.toHaveBeenCalled();
        await next.app.push.deliver(reply);
        expect(send).toHaveBeenCalledTimes(1);
    });
    it("signs raw ES256 provider JWTs and reuses them for 50 minutes", () => {
        const { privateKey, publicKey } = generateKeyPairSync("ec", { namedCurve: "prime256v1" });
        const token = providerToken(privateKey, "kid", "team");
        const jwt = token(1000);
        const [header, claims, signature] = jwt.split(".");
        const decode = (part) => JSON.parse(Buffer.from(part, "base64url").toString());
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
        expect(devices()[0].appearance).toBe("system");
        for (const appearance of ["auto", null, 1, true]) {
            expect((await post("register", { ...registration, appearance })).status).toBe(400);
        }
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
    it.each([{ status: 410 }, { status: 400, reason: "BadDeviceToken" }, { status: 400, reason: "Unregistered" }])("forgets invalid tokens %o", async (result) => {
        const { app, post, devices } = await fixture({ topic, send: async () => result });
        await post("register", registration);
        await app.push.deliver(reply);
        expect(devices()).toHaveLength(0);
    });
    it("ignores a late 410 for a device that has registered again", async () => {
        let finish;
        const send = vi.fn(() => new Promise(resolve => { finish = resolve; }));
        const { app, post, devices } = await fixture({ topic, send });
        await post("register", registration);
        const delivery = app.push.deliver(reply);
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
        await app.push.deliver(reply);
        await app.push.deliver({ ...reply, event: "reply:2" });
        expect(send).toHaveBeenCalledTimes(1);
        expect(devices()[0].last_error).toBe("TooManyRequests");
    });
    it("honors per-device switches, keeps approvals, and sends a committed reply only once", async () => {
        const sent = [];
        const { app, post, client } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        const botID = app.store.createBot("助手");
        await post("register", { ...registration, cliEnabled: false, replyBotIds: [botID] });
        await app.push.deliver(reply);
        await app.push.deliver({ event: "cli", cliSessionKey: "d:codex:s", title: "会话", body: "等你处理" });
        await app.push.deliver({ ...reply, event: "approval:a", kind: "approval" });
        expect(sent).toHaveLength(1);
        const id = app.agents.publish(botID, "assistant", "message", "结果\n```code```\n完成", "answer:synthetic");
        await vi.waitFor(() => expect(sent).toHaveLength(2));
        app.push.published(id);
        await Promise.resolve();
        expect(sent).toHaveLength(2);
        expect(JSON.parse(sent[1].payload)).toMatchObject({ botID, pushSession: client.sessionId, aps: { alert: { body: "结果 完成" } } });
        expect(Array.from(pushLine("😀".repeat(200), ""))).toHaveLength(140);
    });
    it("does not push replies or approvals originating inside external group topics", async () => {
        const sent = [];
        const { app, post } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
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
        const makePendingApproval = (conversationId, targetBotID) => {
            const taskId = app.store.accept(conversationId, "触发审批", `ap-${id()}`, app.store.session);
            const runtimeId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", conversationId).id);
            const conn = app.store.defaultConnection();
            const runId = id(), callId = id(), approvalId = id(), args = JSON.stringify({ action: "skill.delete" }), digest = hash(args);
            const scope = { ...app.store.scope(), task_id: taskId, conversation_id: conversationId, bot_id: targetBotID, runtime_session_id: runtimeId };
            app.store.insert("task_runs", { ...scope, id: runId, run_no: 1, worker_instance_id: "fixture", model_connection_id: conn.id, model_connection_version: conn.version, model_id: "fake", status: "active", started_at: Date.now() });
            app.store.insert("tool_calls", { ...scope, id: callId, run_id: runId, assistant_entry_id: id(), provider_tool_call_id: id(), tool_name: "skill.delete", tool_version: "1", target_kind: "memory", target_id: targetBotID, arguments_json: args, canonical_envelope: args, argument_hash: digest, status: "awaiting_approval", created_at: Date.now() });
            app.store.insert("approvals", { ...app.store.scope(), id: approvalId, tool_call_id: callId, argument_hash: digest, bot_policy_version: app.store.get("SELECT version FROM bot_policies WHERE bot_id=?", targetBotID).version, status: "pending", created_at: Date.now(), expires_at: Date.now() + 60_000 });
            return callId;
        };
        const groupApprovalCallId = makePendingApproval(groupTopic.conversationId, botID);
        app.push.approval(groupApprovalCallId);
        // Cross-bot delegated child conversation inside Bot A's external group must stay silent
        // and expose root_bot_id / root_conversation_id / external_group in state().
        const delegatedChildConv = app.store.createConversation(peerBotID, "跨 Bot 群内委派");
        app.store.run("INSERT OR IGNORE INTO agent_topic_children VALUES(?,?)", delegatedChildConv, groupTopic.conversationId);
        const delegatedApprovalCallId = makePendingApproval(delegatedChildConv, peerBotID);
        app.push.approval(delegatedApprovalCallId);
        const privateTopic = app.agents.createTopic(botID, {
            title: "私人话题",
            audience: "private",
            sourceContext: { channel: "nexbot" },
        });
        const privateApprovalCallId = makePendingApproval(privateTopic.conversationId, botID);
        app.push.approval(privateApprovalCallId);
        app.agents.publish(botID, "assistant", "message", "私密话题回复照常推送", "answer:private-1", null, null, undefined, privateTopic.conversationId);
        const snapshot = app.store.state();
        const snapshotApprovals = snapshot.approvals;
        const privateApproval = snapshotApprovals.find(row => row.call_id === privateApprovalCallId);
        expect(botActivityItems(app.store, app.vault).map(item => item.key))
            .toEqual([`bot:${botID}:approval:${privateApproval?.id}`]);
        const contact = app.agents.contacts(false, true).find(row => row.id === botID);
        expect(contact?.notification_preview).toBe("私密话题回复照常推送");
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
    it("allows standalone and root sessions only, including after workers detach", async () => {
        const { app } = await fixture();
        const make = (id) => ({
            key: `d:codex:${id}`, title: id, nativeId: id, deviceId: "d", engine: "codex",
            cwd: "/", configDir: "/", state: "waiting", hidden: false, online: true, lastActivityAt: 1,
        });
        const rows = [make("root"), make("legacy"), make("worker"), make("old"), make("branch"), make("bot"),
            { ...make("fork"), forkOf: "root" }, { ...make("side"), sideOf: "root" },
            { ...make("hidden"), hidden: true }, { ...make("archived"), archived: true }];
        for (const [id, kind] of [["root", "main"], ["worker", "worker"], ["branch", "fork"]]) {
            app.store.run("INSERT INTO cli_agent_workbench(id,session_key,kind,created_at,updated_at) VALUES(?,?,?,1,1)", id, "d:codex:" + id, kind);
        }
        for (const [id, actor] of [["old", "team:run:lead"], ["bot", "bot:b"]]) {
            app.store.run(`INSERT INTO cli_agent_ops(id,device_id,session_key,op,args_json,status,created_by,created_at)
        VALUES(?,'d',?,'start','{}','succeeded',?,1)`, id, "d:codex:" + id, actor);
        }
        expect(markMobileRoots(app.store, rows).filter(s => s.mobileNotify).map(s => s.title)).toEqual(["root", "legacy"]);
    });
    it("keeps the activity token separate, encrypted and bound to the bell", async () => {
        const { app, post, devices } = await fixture({ topic, send: async () => ({ status: 200 }) });
        const activityToken = "fa".repeat(32);
        expect((await post("register", { ...registration, activityToken: "bad" })).status).toBe(400);
        await post("register", { ...registration, activityToken });
        expect(devices()[0].activity_token).not.toBe(activityToken);
        expect(app.store.decrypt(String(devices()[0].activity_token))).toBe(activityToken);
        await post("register", { ...registration, activityToken, cliEnabled: false });
        expect(devices()[0].activity_token).toBeNull();
        expect(devices()[0].activity_hash).toBeNull();
        expect(devices()[0].token_ciphertext).toBeTruthy();
    });
    it("extracts the result, question or safe approval without copying secrets or shell input", () => {
        const vault = { allMaskEntries: () => [{ value: "private-example-value", label: "private" }] };
        const clean = (s) => notificationText(vault, s);
        expect(clean("已检查全部任务。\n**结论**：修复了重复提醒。\n```sh\nrm private\n```")).toBe("结论：修复了重复提醒。");
        expect(notificationText(vault, "已经完成。\n要立即发布吗？", true)).toBe("要立即发布吗？");
        expect(clean("结果：private-example-value")).toBe("");
        expect(clean("结果：private-**example**-value")).toBe("");
        expect(clean("结果：private-\u200bexample-value")).toBe("");
        expect(clean("密**码**：synthetic")).toBe("");
        expect(clean("结果：" + "a".repeat(140) + "private-**example**-value")).toBe("");
        expect(clean("Authorization: Bearer sensitive")).toBe("");
        const card = { key: "d:codex:s", id: "a", kind: "permission", tool: "Bash",
            summary: "curl https://example.com", detail: "never include", createdAt: 1, expiresAt: 2 };
        expect(requestPreview(card, clean)).toBe("需要执行终端命令，允许吗？");
        expect(requestPreview({ ...card, tool: "shell", detail: "命令：private\n原因：核对签名状态" }, clean))
            .toBe("允许执行终端命令：核对签名状态");
        expect(requestPreview({ ...card, tool: "apply_patch", summary: "更新版本号和发布说明" }, clean))
            .toBe("允许修改文件：更新版本号和发布说明");
        expect(requestPreview({ ...card, kind: "secret-fill" }, clean)).toBe("请填写密钥");
        expect(requestPreview({ ...card, kind: "secret-reveal" }, clean)).toBe("允许使用密钥吗？");
        expect(formatErrorLine("云盘空间不足，备份未完成。")).toBe("云盘空间不足，备份未完成。");
        expect(formatErrorLine("HTTP 502")).toBe("出错：HTTP 502");
        expect(mobileSessionTitle("我想让你看一下移动端通知为什么不弹锁屏？还有灵动岛", clean)).toBe("移动端通知为什么不弹锁屏？");
        expect(mobileSessionTitle("Why does lock screen fail? Also check Live Activity", clean)).toBe("Why does lock screen fail?");
        expect(mobileSessionTitle("核对 /api/state?view=1", clean)).toBe("核对 /api/state?view=1");
        expect(mobileSessionTitle("帮我看一下修复重复推送的问题", clean)).toBe("修复重复推送的问题");
        expect(mobileSessionTitle("帮我看下", clean)).toBe("帮我看下");
        expect(notificationText(vault, "已完成。\n\n本次已将双端默认提醒改为全开，完成结果独立上锁屏。", false, { skipHollow: true }))
            .toBe("本次已将双端默认提醒改为全开，完成结果独立上锁屏。");
        expect(notificationText(vault, "已完成", false, { skipHollow: true })).toBe("");
        // Truncated head with conservative fence handling: never leak code/commands or indeterminate bare fences.
        expect(notificationText(vault, "```sh\nrm -rf /tmp/secret\necho done", false, { truncatedHead: true, skipHollow: true }))
            .toBe("");
        expect(notificationText(vault, "普通文字\n```\nrm -rf /tmp/secret", false, { truncatedHead: true, skipHollow: true }))
            .toBe("");
        expect(notificationText(vault, "const a = 1;\n```\n结论：已完成通知总开关与锁屏适配。", false, { truncatedHead: true, skipHollow: true }))
            .toBe("");
        expect(notificationText(vault, "``sh\nrm -rf /tmp/secret\necho done", false, { truncatedHead: true, skipHollow: true }))
            .toBe("");
        // Complete typed fence right at line 0 must not drop the opening fence or leak commands, while keeping prose after closing fence.
        expect(notificationText(vault, "```sh\nrm -rf /tmp/secret\n```\n结论：已完成通知总开关与锁屏适配。", false, { truncatedHead: true, skipHollow: true }))
            .toBe("结论：已完成通知总开关与锁屏适配。");
        expect(notificationText(vault, "半截文字\n```ts\nconst count = 1;\n```\n结论：已完成通知总开关与锁屏适配。\n```sh\nrm -rf /tmp", false, { truncatedHead: true, skipHollow: true }))
            .toBe("结论：已完成通知总开关与锁屏适配。");
        // Unanchored 400-cp tail without newline or complete sentence boundary is withheld instead of pushed verbatim.
        expect(notificationText(vault, "持续排查移动端通知链路和设备状态同步边界条件".repeat(20), false, { truncatedHead: true, skipHollow: true }))
            .toBe("");
        expect(notificationText(vault, "前面是一段很长的说明被截断了。结论：双端消息通知总开关与锁屏完成提醒已生效。", false, { truncatedHead: true, skipHollow: true }))
            .toBe("结论：双端消息通知总开关与锁屏完成提醒已生效。");
        expect(notificationText(vault, "半截句子被截断了。\n最终结果：3 项检查全部通过。", false, { truncatedHead: true, skipHollow: true }))
            .toBe("最终结果：3 项检查全部通过。");
        // Long single-paragraph summary prefers its conclusion and still redacts markdown-obfuscated secrets anywhere.
        expect(notificationText(vault, "先排查了双端推送与桥接链路的全部边界条件，".repeat(10) + "结束排查。结论：双端通知改造已完成。"))
            .toBe("结论：双端通知改造已完成。");
        expect(notificationText(vault, "前文包含 private-**example**-value。\n结论：已完成。")).toBe("");
    });
    it("never uses a credential-bearing session or bot name as the mobile title", async () => {
        const { app } = await fixture();
        const key = "d:codex:s";
        const title = "验证码：123456";
        app.store.insert("cli_agent_sessions", { key, device_id: "d", engine: "codex", native_id: "s", config_dir: "/",
            cwd: "/", title, state: "waiting", last_activity_at: 1, first_seen_at: 1, updated_at: 1 });
        app.store.insert("cli_agent_requests", { id: "test", session_key: key, kind: "permission", tool: "Bash",
            summary_json: app.store.encrypt(JSON.stringify({ summary: "允许吗？" })), status: "pending", created_at: 1, expires_at: Date.now() + 60_000 });
        expect(app.cliHub.requests(key)[0]?.mobileTitle).toBe("Agent 会话");
        const botId = app.store.createBot(title);
        app.agents.ensure(botId);
        expect(app.agents.contacts(false, true).find(row => row.id === botId)?.notification_title).toBe("助手");
    });
    it("applies the sound cooldown only to devices that received the previous alert", async () => {
        const sent = [];
        const { app, client, login } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        const secondToken = "ef".repeat(32);
        app.push.register(client.sessionId, registration);
        app.push.register(login().sessionId, { ...registration, token: secondToken, replyBotIds: [] });
        await app.push.deliver({ ...reply, urgent: true });
        await app.push.deliver({ ...reply, kind: "approval", event: "approval:2" });
        const sounds = (token) => sent.filter(req => req.token === token).map(req => JSON.parse(req.payload).aps.sound);
        expect(sounds(registration.token)).toEqual(["default", undefined]);
        expect(sounds(secondToken)).toEqual(["default"]);
    });
    it("does not consume an alert while every matching device is temporarily unavailable", async () => {
        const sent = [];
        const { app, post } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        await post("register", registration);
        app.store.run("UPDATE apns_devices SET retry_after=?", Date.now() + 60_000);
        await app.push.deliver(reply);
        expect(sent).toHaveLength(0);
        app.store.run("UPDATE apns_devices SET retry_after=0");
        await app.push.deliver(reply);
        expect(sent).toHaveLength(1);
        await app.push.deliver(reply);
        expect(sent).toHaveLength(1);
    });
    it("aggregates only public status, prioritizes questions and delivers completions as silent active lock-screen alerts", async () => {
        const sent = [];
        const { app, post } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        const view = { key: "d:codex:s", phase: "working", counted: false, rank: 30, since: 1 };
        const state = activityState([view, { ...view, key: "d:codex:q", phase: "asked", rank: 15, mobilePreview: "要发布吗？" },
            { ...view, key: "d:codex:r", phase: "done", rank: 20, mobilePreview: "已修复重复提醒" }]);
        expect(state.items.map(row => row.preview)).toEqual(["要发布吗？", "已修复重复提醒"]);
        expect(state).toMatchObject({
            key: "d:codex:q", phase: "asked", waiting: 1, working: 1, unread: 1,
        });
        await post("register", registration);
        const cli = { event: "done:1", title: "开发", body: "已修复重复提醒", cliSessionKey: view.key };
        await app.push.deliver({ ...cli, completedAt: 1 });
        await app.push.deliver({ ...cli, event: "ask:1" });
        await app.push.deliver({ ...cli, event: "ask:2" });
        expect(sent.map(r => JSON.parse(r.payload).aps.sound)).toEqual([undefined, "default", undefined]);
        expect(new Set(sent.map(r => r.collapseId)).size).toBe(1);
        expect(JSON.parse(sent[0].payload).aps["interruption-level"]).toBe("active");
        expect(JSON.parse(sent[1].payload).aps["interruption-level"]).toBe("active");
        expect(JSON.parse(sent[2].payload).aps["interruption-level"]).toBe("active");
    });
    it("skips the initial snapshot and deduplicates waiting, repeated cards and unchanged attention", async () => {
        const sent = [];
        const { app, post } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        await post("register", registration);
        const key = "d:codex:s";
        const session = { key, title: "会话", deviceId: "d", engine: "codex", nativeId: "s",
            cwd: "/", configDir: "/", state: "waiting", hidden: false, online: true, lastActivityAt: 1 };
        const card = { key, id: "1", kind: "permission", tool: "tool", summary: "确认", createdAt: 1, expiresAt: Date.now() + 5000 };
        const view = { key, phase: "needs_you", counted: true, rank: 10, since: 1 };
        let cards = [];
        let requests;
        let update;
        const snapshot = (sessions) => ({ sessions, needsYou: sessions.length, unread: 0 });
        app.push.observe({
            mobileRoots: () => new Set([session.key]), session: () => session, requests: () => cards, onRequests: fn => { requests = fn; return () => { }; },
        }, { snapshot: () => snapshot([view]), onChange: fn => { update = fn; return () => { }; } });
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
        expect(sent.map(r => JSON.parse(r.payload).aps.alert.body)).toEqual(["需要你确认一下", "允许使用 tool：确认", "请填写密钥", "需要你拍板决定", "运行出错"]);
    });
    it("coalesces silent active Bot answers and keeps knowledge reminders passive", async () => {
        const { push, sent, store, login } = isolatedPush();
        const bot = store.createBot("助手");
        push.register(login().sessionId, { ...registration, replyBotIds: [bot] });
        push.allowReminder = () => true;
        for (const [i, source] of ["answer:first", "answer:second", "knowledge-reminder:today"].entries()) {
            const message = id();
            store.insert("agent_messages", { ...store.scope(), id: message, bot_id: bot, seq: i + 1,
                role: i === 2 ? "system" : "assistant", kind: "message", content: "消息", source_key: source, created_at: Date.now() });
            push.published(message);
        }
        await vi.waitFor(() => expect(sent).toHaveLength(3));
        const payloads = sent.map(r => JSON.parse(r.payload).aps);
        expect(payloads.map(aps => aps["interruption-level"])).toEqual(["active", "active", "passive"]);
        expect(payloads.every(aps => !aps.sound)).toBe(true);
        expect(sent[0].collapseId).toBe(sent[1].collapseId);
    });
    it("routes each visible worker card once through the lead, including a second silent active approval", async () => {
        const { push, sent, login } = isolatedPush();
        push.register(login().sessionId, registration);
        const session = { key: "d:codex:lead", title: "主会话", deviceId: "d", engine: "codex",
            nativeId: "lead", cwd: "/", configDir: "/", state: "idle", hidden: false, online: true, lastActivityAt: 1 };
        const snapshot = (...ids) => ({
            sessions: [{ key: session.key, phase: "needs_you", rank: 10, counted: true, since: 1,
                    mobileTitle: "主会话", workerCards: ids.map(id => ({ id, preview: `工人 api：审批 ${id}` })) }],
            needsYou: 1, unread: 0,
        });
        let emit;
        push.observe({
            mobileRoots: () => new Set([session.key]), session: () => session, requests: () => [], onRequests: () => () => { },
        }, { snapshot: () => snapshot("old"), onChange: fn => { emit = fn; return () => { }; } });
        emit(snapshot("old", "a"));
        emit(snapshot("old", "a", "b"));
        emit(snapshot("a"));
        emit(snapshot("old", "b"));
        await vi.waitFor(() => expect(sent).toHaveLength(2));
        const alerts = sent.map(r => JSON.parse(r.payload));
        expect(alerts.map(a => [a.cliSessionKey, a.aps.alert.title, a.aps.alert.body, a.aps["interruption-level"], a.aps.sound]))
            .toEqual([[session.key, "主会话", "工人 api：审批 a", "active", "default"],
            [session.key, "主会话", "工人 api：审批 b", "active", undefined]]);
    });
    it("fingerprints per-device themes and only exposes numeric progress while working", async () => {
        const { push, sent, login } = isolatedPush();
        const client = login();
        expect(() => push.register(client.sessionId, { ...registration, appearance: null })).toThrow("推送设备参数无效");
        const other = login();
        const view = { key: "d:codex:lead", phase: "working", rank: 30, counted: false, since: 1,
            mobileTeam: { total: 3, done: 2 } };
        expect(activityState([{ ...view, mobilePreview: "private" }]).items[0]).toMatchObject({ preview: "", team: { total: 3, done: 2 } });
        push.observe({
            mobileRoots: () => new Set([view.key]), session: () => null, requests: () => [], onRequests: () => () => { },
        }, { snapshot: () => ({ sessions: [view], needsYou: 0, unread: 0 }), onChange: () => () => { } });
        vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
        cleanup.push(() => { vi.useRealTimers(); });
        const config = { ...registration, activityToken: "de".repeat(32) };
        push.register(other.sessionId, { ...registration, token: "cd".repeat(32), activityToken: "ef".repeat(32) });
        for (const appearance of ["dark", "dark", "light", undefined]) {
            push.register(client.sessionId, { ...config, appearance });
            await vi.advanceTimersByTimeAsync(1500);
        }
        const states = (token) => sent.filter(s => s.token === token).map(s => JSON.parse(s.payload).aps["content-state"]);
        expect(states("ef".repeat(32))).toHaveLength(1);
        expect(states("ef".repeat(32))[0]).not.toHaveProperty("theme");
        expect(states(config.activityToken).map(s => s.theme)).toEqual(["dark", "light", undefined]);
        expect(states(config.activityToken)[0].items[0].team).toEqual(view.mobileTeam);
    });
    it("supports standalone Bot Live Activity without cliEnabled while keeping old clients compatible", async () => {
        const { app, post, devices } = await fixture({ topic, send: async () => ({ status: 200 }) });
        const activityToken = "bc".repeat(32);
        expect((await post("register", { ...registration, activityToken, activityBotEnabled: "yes" })).status).toBe(400);
        // New client: cliEnabled=false + activityBotEnabled=true retains activity_token for Bot-only Live Activity.
        expect((await post("register", { ...registration, cliEnabled: false, activityBotEnabled: true, activityToken })).status).toBe(200);
        expect(devices()).toMatchObject([{ cli_enabled: 0, activity_bot_enabled: 1 }]);
        expect(app.store.decrypt(String(devices()[0].activity_token))).toBe(activityToken);
        // Turning Live Activity off clears activity_token while preserving the device token.
        expect((await post("register", { ...registration, cliEnabled: false, activityBotEnabled: false })).status).toBe(200);
        expect(devices()[0].activity_token).toBeNull();
        expect(devices()[0].activity_bot_enabled).toBe(0);
        expect(devices()[0].token_ciphertext).toBeTruthy();
    });
    it("supports replyMode=all including future bots, per-bot mutes, master off blocking approvals, and old client compatibility", async () => {
        const sent = [];
        const { app, post, login, devices } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        const mutedBot = app.store.createBot("低频助手");
        const legacyClient = login();
        // Old client omitting new fields keeps allowlist-only scope and is never widened.
        expect((await post("register", { ...registration, token: "11".repeat(32), cliEnabled: false, replyBotIds: [] }, legacyClient.token)).status).toBe(200);
        // New client in all-bot mode with one muted bot.
        expect((await post("register", {
            ...registration,
            notificationsEnabled: true,
            cliEnabled: true,
            replyMode: "all",
            replyBotIds: [],
            mutedBotIds: [mutedBot],
            activityBotEnabled: true,
            activityCliEnabled: true,
            activityToken: "de".repeat(32),
        })).status).toBe(200);
        // A bot created AFTER registration is automatically covered by replyMode=all.
        const newlyCreatedBot = app.store.createBot("新助手");
        app.agents.publish(newlyCreatedBot, "assistant", "message", "刚建好就能收到回复", "answer:new-bot-1");
        app.agents.publish(mutedBot, "assistant", "message", "这条应被单 Bot 静音", "answer:muted-bot-1");
        await vi.waitFor(() => expect(sent.filter(r => !r.activity)).toHaveLength(1));
        expect(sent.filter(r => !r.activity).map(r => ({ token: r.token, body: JSON.parse(r.payload).aps.alert.body, level: JSON.parse(r.payload).aps["interruption-level"] })))
            .toEqual([{ token: registration.token, body: "刚建好就能收到回复", level: "active" }]);
        // Approvals still arrive for a muted bot while master switch is ON.
        await app.push.deliver({ event: "approval:muted", title: "低频助手", body: "有一项操作待你批准", botID: mutedBot, kind: "approval" });
        expect(sent.filter(r => !r.activity && r.token === registration.token)).toHaveLength(2);
        // Master switch OFF silences EVERYTHING (approvals, replies, reports, CLI) while keeping standalone Live Activity active.
        sent.length = 0;
        expect((await post("register", {
            ...registration,
            notificationsEnabled: false,
            cliEnabled: false,
            replyMode: "selected",
            replyBotIds: [],
            mutedBotIds: [],
            activityBotEnabled: true,
            activityCliEnabled: true,
            activityToken: "de".repeat(32),
        })).status).toBe(200);
        expect(devices().find(d => d.token_hash === hash(registration.token))).toMatchObject({
            alerts_enabled: 0,
            cli_enabled: 0,
            reply_all_bots: 0,
            activity_bot_enabled: 1,
            activity_cli_enabled: 1,
        });
        await app.push.deliver({ event: "approval:off", title: "新助手", body: "有一项操作待你批准", botID: newlyCreatedBot, kind: "approval" });
        await app.push.deliver({ event: "cli:off", cliSessionKey: "d:codex:main", title: "主会话", body: "需要你确认一下" });
        await app.push.deliver({ event: "reply:off", title: "新助手", body: "完成汇报", botID: newlyCreatedBot, kind: "reply", report: true });
        expect(sent.filter(r => !r.activity && r.token === registration.token)).toEqual([]);
    });
    it("delivers one independent active silent lock-screen notification alongside Live Activity without duplicate fallback", async () => {
        const sent = [];
        const { app, client } = await fixture({ topic, send: async (request) => {
                sent.push(request);
                return { status: request.activity ? 410 : 200 };
            } });
        const botId = app.store.createBot("日报助手");
        const view = { key: "d:codex:s", phase: "done", since: 2, rank: 20, counted: false, mobileTitle: "通知重构", mobilePreview: "双端总开关已完成" };
        app.push.observe({
            mobileRoots: () => new Set([view.key]), session: () => null, requests: () => [], onRequests: () => () => { },
        }, { snapshot: () => ({ sessions: [view], needsYou: 0, unread: 1 }), onChange: () => () => { } });
        vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
        cleanup.push(() => { vi.useRealTimers(); });
        app.push.register(client.sessionId, {
            ...registration,
            notificationsEnabled: true,
            replyMode: "all",
            activityBotEnabled: true,
            activityCliEnabled: true,
            activityToken: "de".repeat(32),
        });
        // Agent completion sends immediately as active without sound; ActivityKit failure (410) must never send a second alert.
        await app.push.deliver({ cliSessionKey: view.key, event: "turn:2", title: "通知重构", body: "双端总开关已完成", completedAt: 2 });
        // Duplicate delivery of same event is ignored.
        await app.push.deliver({ cliSessionKey: view.key, event: "turn:2", title: "通知重构", body: "双端总开关已完成", completedAt: 2 });
        // Routine completion report also sends once as active without sound even when Live Activity updates or fails.
        const reportMsg = app.agents.publish(botId, "assistant", "result", "定时任务「每日巡检」\n所有服务运行正常。", "routine-report:daily-1");
        app.push.published(reportMsg);
        await vi.advanceTimersByTimeAsync(1500);
        const alerts = sent.filter(r => !r.activity);
        expect(alerts).toHaveLength(2);
        expect(alerts.map(r => JSON.parse(r.payload).aps)).toEqual([
            expect.objectContaining({
                alert: { title: "通知重构", body: "双端总开关已完成" },
                "interruption-level": "active",
            }),
            expect.objectContaining({
                alert: { title: "日报助手 · 每日巡检", body: "所有服务运行正常。" },
                "interruption-level": "active",
            }),
        ]);
        for (const req of alerts) {
            expect(JSON.parse(req.payload).aps.sound).toBeUndefined();
        }
        // Live Activity still received its own update independently.
        expect(sent.some(r => r.activity)).toBe(true);
    });
    it("serializes A-B-A updates and rechecks an expired empty timer against the newest unread state", async () => {
        const sent = [];
        let finish;
        const { app, client } = await fixture({ topic, send: request => {
                sent.push(request);
                if (sent.length === 2)
                    return new Promise(resolve => { finish = resolve; });
                return Promise.resolve({ status: 200 });
            } });
        const item = { source: "bot", botId: "b", phase: "working", key: "job", title: "任务", preview: "", since: 1, rank: 30 };
        let items = [item];
        vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
        cleanup.push(() => { vi.useRealTimers(); });
        app.push.observeBots(() => items);
        app.push.register(client.sessionId, { ...registration, activityBotEnabled: true, activityToken: "de".repeat(32), replyBotIds: [] });
        await vi.advanceTimersByTimeAsync(1500);
        items = [{ ...item, phase: "needs_you" }];
        app.push.activityChanged();
        await vi.advanceTimersByTimeAsync(1500);
        items = [item];
        app.push.activityChanged();
        await vi.advanceTimersByTimeAsync(1500);
        expect(sent).toHaveLength(2);
        finish({ status: 200 });
        await vi.advanceTimersByTimeAsync(0);
        expect(sent.map(r => JSON.parse(r.payload).aps["content-state"].phase)).toEqual(["working", "needs_you", "working"]);
        items = [];
        app.push.activityChanged();
        await vi.advanceTimersByTimeAsync(1500 + 59_000);
        items = [{ ...item, key: "report", phase: "done" }];
        app.push.activityChanged();
        await vi.advanceTimersByTimeAsync(1000);
        expect(JSON.parse(sent.at(-1).payload).aps).toMatchObject({ event: "update", "content-state": { unread: 1 } });
        await vi.advanceTimersByTimeAsync(180_000);
        expect(JSON.parse(sent.at(-1).payload).aps.event).toBe("end");
    });
    it("keeps another routine's unread failure behind more than thirty reports of the same routine", async () => {
        const { app } = await fixture();
        app.store.saveConfig({ provider: "openai", endpoint: "https://fixture.invalid/v1", model: "fake", apiKey: "synthetic" });
        const botId = app.store.createBot("助手");
        app.agents.ensure(botId);
        const at = Date.now();
        app.store.insert("agent_routines", { id: "daily", bot_id: botId, name: "巡检", prompt: "巡检", schedule_kind: "interval",
            interval_ms: 300_000, time_zone: "UTC", enabled: 0, created_at: at });
        app.agents.publish(botId, "system", "error", "同步失败", "routine-report:other", null, null, at - 3600_000);
        const conv = app.store.createConversation(botId, "巡检");
        for (let i = 0; i < 31; i++) {
            const task = app.store.accept(conv, "巡检", `run:${i}`);
            app.store.run("UPDATE tasks SET status='succeeded', ended_at=? WHERE id=?", at, task);
            app.store.insert("routine_occurrences", { id: `run:${i}`, routine_id: "daily", routine_version: 1, scheduled_at: at + i,
                status: "succeeded", task_id: task, created_at: at, name: "巡检", prompt: "巡检", task_kind: "monitor", trigger_source: "manual" });
            app.agents.publish(botId, "assistant", "result", `第 ${i} 次`, `routine-report:${task}`, task, null, at + i);
        }
        const rows = botActivityItems(app.store, app.vault, { at: at + 31 });
        expect(rows.map(r => r.phase)).toEqual(["error", "done"]);
        expect(rows[1].preview).toBe("第 30 次");
    });
    it("aggregates Bot jobs, approvals and reports without double-counting, chat leaks or stale history", async () => {
        const { app } = await fixture({ topic, send: async () => ({ status: 200 }) });
        app.store.saveConfig({ provider: "openai", endpoint: "https://fixture.invalid/v1", model: "fake", apiKey: "synthetic" });
        const botId = app.store.createBot("小助手");
        app.agents.ensure(botId);
        const nowMs = Date.now();
        // Ordinary chat reply (`answer:*`) must never enter Live Activity.
        app.agents.publish(botId, "assistant", "message", "晚上好，有什么我可以帮忙的？", "answer:chat-1", null, null, nowMs);
        expect(botActivityItems(app.store, app.vault, { at: nowMs })).toEqual([]);
        // Active background job + pending approval on the same job must count ONCE (as needs_you, not duplicated).
        const convA = app.store.createConversation(botId, "后台任务：机票改签");
        const taskA = app.store.accept(convA, "后台任务：机票改签", "job:job-a:1");
        app.store.insert("agent_jobs", {
            id: "job-a", bot_id: botId, conversation_id: convA, origin_task_id: null, todo_id: null,
            title: "机票改签", brief_json: "{}", source_key: "job-start:a", created_at: nowMs - 5_000,
        });
        const runtimeId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convA).id);
        const connection = app.store.defaultConnection();
        const digest = hash("fixture-approval");
        app.store.insert("task_runs", {
            ...app.store.scope(), task_id: taskA, conversation_id: convA, bot_id: botId, runtime_session_id: runtimeId,
            id: "run-a", run_no: 1, worker_instance_id: "fixture", model_connection_id: connection.id,
            model_connection_version: connection.version, model_id: "fake", status: "active", started_at: nowMs - 3_000,
        });
        app.store.insert("tool_calls", {
            id: "call-a", task_id: taskA, run_id: "run-a", ...app.store.scope(), conversation_id: convA, bot_id: botId,
            runtime_session_id: runtimeId, assistant_entry_id: "e-a", provider_tool_call_id: "p-a",
            tool_name: "connector.call", tool_version: "1", target_kind: "connector", target_id: "c1",
            arguments_json: JSON.stringify({ secret: "Bearer top-secret-token" }), canonical_envelope: "{}", argument_hash: digest,
            status: "awaiting_approval", authorization_snapshot_json: "{}", created_at: nowMs - 2_000,
        });
        app.store.insert("approvals", {
            id: "appr-a", tool_call_id: "call-a", ...app.store.scope(), argument_hash: digest,
            bot_policy_version: 1, status: "pending", created_at: nowMs - 2_000, expires_at: nowMs + 60_000,
        });
        app.store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", taskA);
        // Second running background job without approval -> working.
        const convB = app.store.createConversation(botId, "后台任务：整理报销单");
        app.store.accept(convB, "后台任务：整理报销单", "job:job-b:1");
        app.store.insert("agent_jobs", {
            id: "job-b", bot_id: botId, conversation_id: convB, origin_task_id: null, todo_id: null,
            title: "整理报销单", brief_json: "{}", source_key: "job-start:b", created_at: nowMs - 4_000,
        });
        // Settled failed job-report (stored as role='system', kind='error') -> error once, cleared once read.
        const convC = app.store.createConversation(botId, "后台任务：同步云盘");
        const taskC = app.store.accept(convC, "后台任务：同步云盘", "job:job-c:1");
        app.store.run("UPDATE tasks SET status='failed',ended_at=? WHERE id=?", nowMs - 1_000, taskC);
        app.store.insert("agent_jobs", {
            id: "job-c", bot_id: botId, conversation_id: convC, origin_task_id: null, todo_id: null,
            title: "同步云盘", brief_json: "{}", source_key: "job-start:c", created_at: nowMs - 10_000,
        });
        const msgC = app.agents.publishReport(botId, "system", "error", "后台任务「同步云盘」\n网盘剩余空间不足，42 张原图尚未上传。", "job-report:rep-c", taskC);
        app.store.insert("agent_job_reports", {
            id: "rep-c", job_id: "job-c", task_id: taskC, state: "failed",
            summary: "网盘剩余空间不足，42 张原图尚未上传。", question: null, waiting_for: null, automatic: 0,
            message_id: msgC, created_at: nowMs - 1_000,
        });
        // Unread routine-report (succeeded) and cancelled routine-report (must be ignored).
        const convR1 = app.store.createConversation(botId, "例行任务：每日早报");
        const taskR1 = app.store.accept(convR1, "每日早报", "routine:r1");
        app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", nowMs - 500, taskR1);
        app.agents.publishReport(botId, "assistant", "result", "定时任务「每日早报」\n今日重点日程已整理完毕。", `routine-report:${taskR1}`, taskR1);
        const convR2 = app.store.createConversation(botId, "例行任务：已取消巡检");
        const taskR2 = app.store.accept(convR2, "已取消巡检", "routine:r2");
        app.store.run("UPDATE tasks SET status='cancelled',ended_at=? WHERE id=?", nowMs - 500, taskR2);
        app.agents.publishReport(botId, "system", "error", "定时任务「已取消巡检」\n已停止", `routine-report:${taskR2}`, taskR2);
        const bots = botActivityItems(app.store, app.vault, { at: nowMs });
        expect(bots.map(b => [b.phase, b.title, b.preview])).toEqual([
            ["error", "小助手 · 同步云盘", "网盘剩余空间不足，42 张原图尚未上传。"],
            ["needs_you", "小助手 · 机票改签", "需要调用连接器，允许吗？"],
            ["done", "小助手 · 每日早报", "今日重点日程已整理完毕。"],
            ["working", "小助手 · 整理报销单", ""],
        ]);
        // Mix Bot + Agent main session in unified activityState.
        const agentView = {
            key: "d:codex:main", phase: "asked", counted: false, rank: 15, since: nowMs - 1_500,
            mobileTitle: "旅行预算表", mobilePreview: "酒店押金按每人还是每间分摊？",
        };
        const merged = activityState([agentView], bots);
        expect(merged).toMatchObject({ waiting: 3, working: 1, unread: 1, phase: "error", source: "bot", botId });
        expect(merged.items).toHaveLength(2);
        expect(merged.items[0]).toMatchObject({ phase: "error", source: "bot", botId, title: "小助手 · 同步云盘" });
        expect(merged.items[1]).toMatchObject({ phase: "needs_you", source: "bot", botId, title: "小助手 · 机票改签" });
        // Verify the recency limit while these reports are still unread.
        const staleReport = botActivityItems(app.store, app.vault, { at: nowMs + 48 * 3600_000 });
        expect(staleReport.some(b => b.key.includes(":report:"))).toBe(false);
        // Reading the Bot inbox immediately clears read job-reports and routine-reports.
        const maxSeq = Number(app.store.get("SELECT MAX(seq) seq FROM agent_messages WHERE bot_id=?", botId)?.seq ?? 0);
        app.agents.read(botId, maxSeq);
        const afterRead = botActivityItems(app.store, app.vault, { at: nowMs });
        expect(afterRead.map(b => b.phase)).toEqual(["needs_you", "working"]);
    });
    it("delivers system/error job reports with sound, ready job reports as active silent lock-screen alerts alongside Live Activity, and ordinary chat as silent active", async () => {
        const sent = [];
        const { app, post } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        app.store.saveConfig({ provider: "openai", endpoint: "https://fixture.invalid/v1", model: "fake", apiKey: "synthetic" });
        const botId = app.store.createBot("财务助理");
        app.agents.ensure(botId);
        const activityToken = "de".repeat(32);
        await post("register", { ...registration, cliEnabled: false, activityBotEnabled: true, activityToken, replyBotIds: [botId] });
        // Failed job-report (system/error) still sends an immediate alert (with sound) to opted-in device.
        const convErr = app.store.createConversation(botId, "后台任务：导出账单");
        const taskErr = app.store.accept(convErr, "导出账单", "job:err:1");
        app.store.run("UPDATE tasks SET status='failed',ended_at=? WHERE id=?", Date.now(), taskErr);
        app.store.insert("agent_jobs", {
            id: "job-err", bot_id: botId, conversation_id: convErr, origin_task_id: null, todo_id: null,
            title: "导出账单", brief_json: "{}", source_key: "job-start:err", created_at: Date.now() - 2_000,
        });
        const errMsg = app.agents.publishReport(botId, "system", "error", "后台任务「导出账单」\n表格格式不兼容，未能导出。", "job-report:rep-err", taskErr);
        app.store.insert("agent_job_reports", {
            id: "rep-err", job_id: "job-err", task_id: taskErr, state: "failed",
            summary: "表格格式不兼容，未能导出。", question: null, waiting_for: null, automatic: 0,
            message_id: errMsg, created_at: Date.now(),
        });
        await vi.waitFor(() => expect(sent.some(r => !r.activity && JSON.parse(r.payload).aps?.alert?.body === "表格格式不兼容，未能导出。")).toBe(true));
        const errAlert = sent.find(r => !r.activity && JSON.parse(r.payload).aps?.alert?.body === "表格格式不兼容，未能导出。");
        expect(JSON.parse(errAlert.payload).aps.sound).toBe("default");
        const snapshot = app.stateBody({ user_id: app.store.owner }, "summary", app.origin);
        expect(snapshot.bots).toContainEqual(expect.objectContaining({
            id: botId,
            notification_title: "财务助理",
            notification_report: true,
            notification_report_title: "财务助理 · 导出账单",
            notification_urgent: true,
        }));
        // Mark the error read so a subsequent ready report fits inside the top-2 Live Activity items.
        const errSeq = Number(app.store.get("SELECT MAX(seq) seq FROM agent_messages WHERE bot_id=?", botId)?.seq ?? 0);
        app.agents.read(botId, errSeq);
        // Normal ready job-report updates Live Activity AND sends one independent active silent lock-screen notification.
        const convOk = app.store.createConversation(botId, "后台任务：月度对账");
        const taskOk = app.store.accept(convOk, "月度对账", "job:ok:1");
        app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), taskOk);
        app.store.insert("agent_jobs", {
            id: "job-ok", bot_id: botId, conversation_id: convOk, origin_task_id: null, todo_id: null,
            title: "月度对账", brief_json: "{}", source_key: "job-start:ok", created_at: Date.now() - 2_000,
        });
        const okMsg = app.agents.publishReport(botId, "assistant", "result", "后台任务「月度对账」\n本月 18 笔账单已全部核对一致。", "job-report:rep-ok", taskOk);
        app.store.insert("agent_job_reports", {
            id: "rep-ok", job_id: "job-ok", task_id: taskOk, state: "ready",
            summary: "本月 18 笔账单已全部核对一致。", question: null, waiting_for: null, automatic: 0,
            message_id: okMsg, created_at: Date.now(),
        });
        // Ordinary chat (`answer:*`) stays silent active and off Live Activity.
        app.agents.publish(botId, "assistant", "message", "好的，有需要随时叫我。", "answer:chat-after");
        await vi.waitFor(() => expect(sent.some(r => !r.activity && JSON.parse(r.payload).aps?.alert?.body === "好的，有需要随时叫我。")).toBe(true));
        await vi.waitFor(() => expect(sent.some(r => r.activity && JSON.parse(r.payload).aps["content-state"].items
            .some((item) => item.key === `bot:${botId}:report:${okMsg}`))).toBe(true), { timeout: 4000 });
        const okAlerts = sent.filter(r => !r.activity && JSON.parse(r.payload).aps?.alert?.body === "本月 18 笔账单已全部核对一致。");
        expect(okAlerts).toHaveLength(1);
        expect(JSON.parse(okAlerts[0].payload).aps).toMatchObject({
            alert: { title: "财务助理 · 月度对账", body: "本月 18 笔账单已全部核对一致。" },
            "interruption-level": "active",
        });
        expect(JSON.parse(okAlerts[0].payload).aps.sound).toBeUndefined();
        const chatAlert = sent.find(r => !r.activity && JSON.parse(r.payload).aps?.alert?.body === "好的，有需要随时叫我。");
        expect(JSON.parse(chatAlert.payload).aps["interruption-level"]).toBe("active");
        expect(okAlerts[0].collapseId).not.toBe(chatAlert.collapseId);
    });
    it("reports truthful session APNs registration and delivery issue booleans in /api/state without leaking errors", async () => {
        let nextStatus = { status: 429, reason: "TooManyRequests" };
        const { app, client, login, post, devices } = await fixture({ topic, send: async () => nextStatus });
        const sessionRow = { id: client.sessionId, user_id: app.store.owner, client_name: "iPhone" };
        // Before registration: topic is present, apnsRegistered is false, no delivery issue.
        const before = app.stateBody(sessionRow, "summary", app.origin);
        expect(before.apnsTopic).toBe(topic);
        expect(before.apnsRegistered).toBe(false);
        expect(before.apnsDeliveryIssue).toBeUndefined();
        // After registration: apnsRegistered becomes true.
        expect((await post("register", registration)).status).toBe(200);
        const registeredState = app.stateBody(sessionRow, "summary", app.origin);
        expect(registeredState.apnsRegistered).toBe(true);
        expect(registeredState.apnsDeliveryIssue).toBeUndefined();
        // Transient APNs failure marks apnsDeliveryIssue=true without exposing raw reason text.
        await app.push.deliver(reply);
        const failingState = app.stateBody(sessionRow, "summary", app.origin);
        expect(failingState.apnsRegistered).toBe(true);
        expect(failingState.apnsDeliveryIssue).toBe(true);
        expect(JSON.stringify(failingState)).not.toContain("TooManyRequests");
        // Switching to a fresh session with the same device token clears stale last_error / retry_after.
        const nextLogin = login();
        expect((await post("register", registration, nextLogin.token)).status).toBe(200);
        expect(devices()[0].last_error).toBeNull();
        expect(devices()[0].retry_after).toBe(0);
        const refreshedState = app.stateBody({ id: nextLogin.sessionId, user_id: app.store.owner, client_name: "iPhone" }, "summary", app.origin);
        expect(refreshedState.apnsRegistered).toBe(true);
        expect(refreshedState.apnsDeliveryIssue).toBeUndefined();
        // After APNs 410 deletes the row, /api/state immediately reflects apnsRegistered=false.
        nextStatus = { status: 410, reason: "Unregistered" };
        await app.push.deliver({ ...reply, event: "reply:410" });
        const after410 = app.stateBody({ id: nextLogin.sessionId, user_id: app.store.owner, client_name: "iPhone" }, "summary", app.origin);
        expect(after410.apnsRegistered).toBe(false);
        expect(after410.apnsDeliveryIssue).toBeUndefined();
    });
    it("delivers one silent main-session APNs completion despite desktop-auto seen and suppresses on mobile seen or restart", async () => {
        const sent = [];
        const { app, post } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        await post("register", {
            ...registration,
            notificationsEnabled: true,
            cliEnabled: true,
            replyMode: "all",
        });
        const key = "d:codex:main";
        const session = {
            key, title: "主会话", deviceId: "d", engine: "codex", nativeId: "main",
            cwd: "/", configDir: "/", state: "idle", hidden: false, online: true, lastActivityAt: 1,
        };
        let emit;
        const seededDone = {
            key, phase: "done", rank: 20, counted: false, since: 100,
            mobileTitle: "主会话", mobilePreview: "启动前已完成的旧结论",
        };
        app.push.observe({
            mobileRoots: () => new Set([key]),
            session: () => session,
            requests: () => [],
            onRequests: () => () => { },
        }, {
            // Seed with an already-matured mobileCompletion to verify restart never replays stale alerts.
            snapshot: () => ({ sessions: [], needsYou: 0, unread: 0, mobileCompletions: [seededDone] }),
            onChange: fn => { emit = fn; return () => { }; },
        });
        // Replaying the seeded completion does not send a stale alert.
        emit({ sessions: [], needsYou: 0, unread: 0, mobileCompletions: [seededDone] });
        await Promise.resolve();
        expect(sent).toHaveLength(0);
        // Desktop auto-seen transitions to idle during grace, then emits one silent mobileCompletion at 20s.
        emit({ sessions: [{ key, phase: "idle", rank: 40, counted: false, since: 200, mobilePendingResult: true }], needsYou: 0, unread: 0 });
        const nextDone = {
            key, phase: "done", rank: 20, counted: false, since: 200,
            mobileTitle: "主会话", mobilePreview: "结论：电脑挂着自动已读时手机仍可收到一次静默完成提醒。",
        };
        emit({ sessions: [], needsYou: 0, unread: 0, mobileCompletions: [nextDone] });
        await vi.waitFor(() => expect(sent).toHaveLength(1));
        expect(JSON.parse(sent[0].payload)).toMatchObject({
            cliSessionKey: key,
            aps: {
                alert: { title: "主会话", body: "结论：电脑挂着自动已读时手机仍可收到一次静默完成提醒。" },
                "interruption-level": "active",
            },
        });
        expect(JSON.parse(sent[0].payload).aps.sound).toBeUndefined();
        // Duplicate emission of the same (key, done, since=200) must not send a second push.
        emit({ sessions: [], needsYou: 0, unread: 0 });
        emit({ sessions: [nextDone], needsYou: 0, unread: 1 });
        await Promise.resolve();
        expect(sent).toHaveLength(1);
    });
    it("sanitizes safe device display names as main-session card subtitles and omits technical IDs, paths, or secrets", () => {
        const vault = { allMaskEntries: () => [{ value: "private-host-secret", label: "host" }] };
        const clean = (value) => notificationText(vault, value);
        expect(mobileDeviceSubtitle("Studio Mac", clean, "dev-1")).toBe("Studio Mac");
        expect(mobileDeviceSubtitle("公司台式机", clean, "dev-1")).toBe("公司台式机");
        expect(mobileDeviceSubtitle("MacBook-Pro.local", clean, "dev-1")).toBe("MacBook-Pro");
        expect(mobileDeviceSubtitle("550e8400-e29b-41d4-a716-446655440000", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("dev_abcdef123456", clean, "dev_abcdef123456")).toBeUndefined();
        expect(mobileDeviceSubtitle("a1b2c3d4e5f60718", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("/Users/alice/Mac", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("C:\\Users\\bob", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("192.168.1.42", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("alice@corp.example", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("build-01.prod.internal", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("d:codex:main", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("private-host-secret", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("验证码：123456", clean)).toBeUndefined();
        expect(mobileDeviceSubtitle("", clean)).toBeUndefined();
    });
    it.each([
        { label: "with Live Activity ON and updating", liveOn: true },
        { label: "with Live Activity OFF", liveOn: false },
    ])("delivers independent alert notification cards ($label) for main Agent and Bot with safe subtitle routing", async ({ liveOn }) => {
        const sent = [];
        const { app, client } = await fixture({ topic, send: async (request) => { sent.push(request); return { status: 200 }; } });
        const botId = app.store.createBot("产品助手");
        const safeDeviceId = "dev-safe-mac";
        const unsafeDeviceId = "550e8400-e29b-41d4-a716-446655440000";
        app.store.insert("devices", {
            id: safeDeviceId, ...app.store.scope(), name: "家里 MacBook", platform: "macos",
            protocol_version: "dcp/1", status: "bound", capabilities_json: "{}", created_at: Date.now(),
        });
        app.store.insert("devices", {
            id: unsafeDeviceId, ...app.store.scope(), name: unsafeDeviceId, platform: "macos",
            protocol_version: "dcp/1", status: "bound", capabilities_json: "{}", created_at: Date.now(),
        });
        const safeKey = `${safeDeviceId}:codex:main`;
        const unsafeKey = `${unsafeDeviceId}:codex:err`;
        const sessionsByKey = new Map([
            [safeKey, {
                    key: safeKey, title: "通知卡片核查", deviceId: safeDeviceId, engine: "codex", nativeId: "main",
                    cwd: "/", configDir: "/", state: "idle", hidden: false, online: true, lastActivityAt: 1,
                }],
            [unsafeKey, {
                    key: unsafeKey, title: "部署检查", deviceId: unsafeDeviceId, engine: "codex", nativeId: "err",
                    cwd: "/", configDir: "/", state: "idle", hidden: false, online: true, lastActivityAt: 1,
                }],
        ]);
        let currentSnap = { sessions: [], needsYou: 0, unread: 0 };
        let emitListener;
        const emit = (snap) => {
            currentSnap = snap;
            emitListener(snap);
        };
        app.push.observe({
            mobileRoots: () => new Set([safeKey, unsafeKey]),
            session: key => sessionsByKey.get(key) ?? null,
            requests: () => [],
            onRequests: () => () => { },
        }, {
            snapshot: () => currentSnap,
            onChange: fn => { emitListener = fn; return () => { }; },
        });
        vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
        cleanup.push(() => { vi.useRealTimers(); });
        app.push.register(client.sessionId, {
            ...registration,
            notificationsEnabled: true,
            cliEnabled: true,
            replyMode: "all",
            activityBotEnabled: liveOn,
            activityCliEnabled: liveOn,
            ...(liveOn ? { activityToken: "de".repeat(32) } : {}),
        });
        // 1. Main Agent completion (active silent) with safe device subtitle + desktop-auto main Agent error (timely sound) with unsafe device name omitted.
        emit({
            sessions: [
                { key: safeKey, phase: "done", rank: 20, counted: false, since: 100, mobileTitle: "通知卡片核查", mobilePreview: "结论：通知中心独立卡片已生效。" },
            ],
            needsYou: 0,
            unread: 1,
            mobileCompletions: [
                { key: unsafeKey, phase: "error", rank: 0, counted: true, since: 120, mobileTitle: "部署检查", mobilePreview: "HTTP 502", error: "HTTP 502" },
            ],
        });
        // 2. Bot ordinary reply (active without sound) and routine completion report (active silent, separate collapseId).
        const chatMsg = app.agents.publish(botId, "assistant", "message", "好的，已经帮你记下了。", "answer:card-chat-1");
        app.push.published(chatMsg);
        const reportMsg = app.agents.publish(botId, "assistant", "result", "定时任务「早报整理」\n今天有 3 条重要进展。", "routine-report:card-rep-1");
        app.push.published(reportMsg);
        await vi.advanceTimersByTimeAsync(1600);
        await vi.advanceTimersByTimeAsync(100);
        const alerts = sent.filter(r => !r.activity);
        const activities = sent.filter(r => r.activity);
        expect(activities.length > 0).toBe(liveOn);
        expect(alerts).toHaveLength(4);
        const byBody = (body) => alerts.find(r => JSON.parse(r.payload).aps?.alert?.body === body);
        const doneCard = byBody("结论：通知中心独立卡片已生效。");
        const errCard = byBody("出错：HTTP 502");
        const chatCard = byBody("好的，已经帮你记下了。");
        const reportCard = byBody("今天有 3 条重要进展。");
        expect(JSON.parse(doneCard.payload)).toMatchObject({
            cliSessionKey: safeKey,
            aps: {
                alert: { title: "通知卡片核查", subtitle: "家里 MacBook", body: "结论：通知中心独立卡片已生效。" },
                "interruption-level": "active",
            },
        });
        expect(JSON.parse(doneCard.payload).aps.sound).toBeUndefined();
        expect(JSON.parse(errCard.payload)).toMatchObject({
            cliSessionKey: unsafeKey,
            aps: {
                alert: { title: "部署检查", body: "出错：HTTP 502" },
                "interruption-level": "active",
                sound: "default",
            },
        });
        expect(JSON.parse(errCard.payload).aps.alert.subtitle).toBeUndefined();
        expect(JSON.parse(chatCard.payload)).toMatchObject({
            botID: botId,
            kind: "reply",
            aps: {
                alert: { title: "产品助手", body: "好的，已经帮你记下了。" },
                "interruption-level": "active",
            },
        });
        expect(JSON.parse(chatCard.payload).aps.sound).toBeUndefined();
        expect(JSON.parse(reportCard.payload)).toMatchObject({
            botID: botId,
            kind: "reply",
            aps: {
                alert: { title: "产品助手 · 早报整理", body: "今天有 3 条重要进展。" },
                "interruption-level": "active",
            },
        });
        expect(JSON.parse(reportCard.payload).aps.sound).toBeUndefined();
        expect(reportCard.collapseId).not.toBe(chatCard.collapseId);
        expect(doneCard.collapseId).not.toBe(errCard.collapseId);
    });
});
