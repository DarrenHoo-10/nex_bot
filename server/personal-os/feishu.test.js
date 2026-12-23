import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createPersonalApp } from "./index.ts";
import { taskAudience } from "./memory-scope.ts";
import { hash, id } from "./store.ts";
import { startFakeFeishu, messageEvent, cardActionEvent } from "./testing/fake-feishu.ts";
import { reportBody } from "./feishu/module.ts";
import { defaultAppearance, plushIds } from "../../shared/personal-appearance.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
const cleanup = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse())
    await close(); });
async function until(check) { const end = Date.now() + 25_000; while (!await check()) {
    if (Date.now() > end)
        throw new Error("Feishu fixture timed out");
    await new Promise((resolve) => setTimeout(resolve, 30));
} }
async function startReachable(start) {
    for (let attempt = 1;; attempt++) {
        const service = await start();
        try {
            // This host's ephemeral pool includes ports rejected by Fetch. Probe before any chat operation.
            const probe = await fetch(service.origin + "/health", { signal: AbortSignal.timeout(5_000) });
            await probe.arrayBuffer();
            return service;
        }
        catch (error) {
            await service.close();
            if (attempt >= 8 || !(error instanceof Error && error.cause instanceof Error && error.cause.message === "bad port"))
                throw error;
        }
    }
}
async function fixture(profileAssets = false) {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-feishu-fixture-")), key = randomBytes(32), token = "synthetic-owner";
    cleanup.push(async () => { if (path.dirname(root).toLowerCase() !== os.tmpdir().toLowerCase() || !path.basename(root).startsWith("nex-feishu-fixture-"))
        throw new Error("Unsafe cleanup"); rmSync(root, { recursive: true, force: true }); });
    const fake = await startReachable(() => startFakeFeishu()), model = await startFakeModel();
    cleanup.push(() => fake.close(), () => model.close());
    const proxyFetch = (input, init) => fetch(String(input).replaceAll("https://open.feishu.cn", fake.origin).replaceAll("https://accounts.feishu.cn", fake.origin).replaceAll("https://s1-imfile.feishucdn.com", fake.origin), init);
    if (profileAssets) {
        mkdirSync(path.join(root, "feishu-avatars"));
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=", "base64");
        writeFileSync(path.join(root, "feishu-avatars", "plush-blue.png"), png);
        writeFileSync(path.join(root, "feishu-avatars", "plush-apricot.png"), png);
    }
    const app = await startReachable(() => createPersonalApp({ dir: root, key, token, identity: false, memoryRuntime: false, ...(profileAssets ? { uiDir: root, publicOrigin: "https://nexbot.example.test" } : {}), feishu: { registerApp: fake.registerApp, transport: fake.createTransport, fetchImpl: proxyFetch } }));
    cleanup.push(() => app.close());
    app.store.saveConfig({ provider: "openai", endpoint: model.origin + "/v1", model: "fixture", apiKey: "synthetic-only" });
    app.store.createBot("秘书");
    const bot = app.store.all("SELECT * FROM bots ORDER BY created_at")[0];
    if (profileAssets)
        app.agents.ensure(String(bot.id));
    async function api(route, data) {
        const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" }, ...(data ? { method: "POST", body: JSON.stringify(data) } : {}) });
        return { status: response.status, body: await response.json() };
    }
    async function state() { return (await api("state")).body.feishu; }
    async function connectFake() {
        expect((await api("feishu/register/start", { botId: bot.id })).status).toBe(200);
        await until(() => fake.sent !== undefined && app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected");
    }
    return { app, fake, model, bot, api, state, connectFake, token };
}
describe("feishu connector in disposable Core", () => {
    it("reuses a group's list and avatar for five minutes, then refreshes both", async () => {
        const f = await fixture();
        await f.connectFake();
        const [app] = (await f.state()).apps;
        const route = "feishu/groups?id=" + app.id;
        const calls = (path) => f.fake.apiCalls.filter(call => call.path === path).length;
        const group = { chatId: "oc_cached", name: "开发协作", avatar: "https://s1-imfile.feishucdn.com/fixture-avatar/first.png" };
        f.fake.setChats([group]);
        const results = await Promise.all([f.api(route), f.api(route)]);
        expect(calls("/open-apis/im/v1/chats")).toBe(1);
        const original = results[0].body.groups[0].avatarUrl;
        const requestAvatar = (asset) => fetch(f.app.origin + asset, { headers: { Authorization: `Bearer ${f.token}` } });
        expect((await fetch(f.app.origin + original)).status).toBe(401);
        const downloads = await Promise.all([requestAvatar(original), requestAvatar(original)]);
        for (const download of downloads) {
            expect(download.status).toBe(200);
            expect(download.headers.get("Cache-Control")).toBe("private, max-age=300");
            expect((await download.arrayBuffer()).byteLength).toBeGreaterThan(0);
        }
        expect(calls("/fixture-avatar/first.png")).toBe(1);
        const wallClock = Date.now.bind(Date);
        const clock = vi.spyOn(Date, "now").mockImplementation(() => wallClock() + 299_000);
        try {
            f.fake.setChats([{ ...group, avatar: "https://s1-imfile.feishucdn.com/fixture-avatar/second.png" }]);
            await f.api(route);
            expect(calls("/open-apis/im/v1/chats")).toBe(1);
            await (await requestAvatar(original)).arrayBuffer();
            expect(calls("/fixture-avatar/first.png")).toBe(1);
            clock.mockImplementation(() => wallClock() + 301_000);
            const fresh = (await f.api(route)).body.groups;
            expect(calls("/open-apis/im/v1/chats")).toBe(2);
            expect(fresh[0].avatarUrl).not.toBe(original);
            expect((await requestAvatar(original)).status).toBe(404);
            expect((await requestAvatar(fresh[0].avatarUrl)).status).toBe(200);
            expect(calls("/fixture-avatar/second.png")).toBe(1);
        }
        finally {
            clock.mockRestore();
        }
    }, 30_000);
    it("keeps native Feishu connectors out of generic management and syncs the explicitly selected profile", async () => {
        const f = await fixture(true);
        const missing = await f.api("feishu/register/start", { botId: "" });
        expect(missing.status).toBe(400);
        await f.connectFake();
        expect(f.fake.registrationRequests[0]).toMatchObject({
            appPreset: { name: "秘书", avatar: "https://nexbot.example.test/feishu-avatars/plush-blue.png" },
            addons: { scopes: { tenant: expect.arrayContaining(["application:application:patch"]) } },
        });
        const [app] = (await f.state()).apps;
        expect((await f.api("state")).body.connectors).toContainEqual(expect.objectContaining({ id: app.id, kind: "feishu" }));
        expect((await f.api("connectors/delete", { id: app.id, version: app.version })).status).toBe(400);
        expect((await f.state()).apps).toHaveLength(1);
        expect((await f.api("bots/update", { id: f.bot.id, version: f.bot.version, name: "开发助手" })).status).toBe(200);
        expect((await f.api("bots/appearance", { id: f.bot.id, version: 0, appearance: { kind: "plush", id: "apricot" } })).status).toBe(200);
        const profilePath = "/open-apis/application/v7/applications/cli_fake/base";
        await until(() => f.app.store.get("SELECT profile_status FROM personal_feishu_apps")?.profile_status === "publication");
        expect(f.fake.apiCalls.filter(call => call.path === profilePath).at(-1)).toMatchObject({
            method: "PATCH", body: { i18ns: [{ i18n_key: "zh_cn", name: "开发助手" }], avatar_url: "https://s1-imfile.feishucdn.com/fixture-avatar.png" },
        });
        expect(f.fake.apiCalls.some(call => call.path.endsWith("/app_avatar/upload") && String(call.body.raw).includes('name="avatar"'))).toBe(true);
        const message = (messageId, parentId) => messageEvent({
            messageId, parentId, chatId: "oc_profile", senderOpenId: "ou_owner", content: JSON.stringify({ text: messageId }),
        });
        const receiverOf = (messageId) => f.app.store.get("SELECT t.bot_id FROM personal_feishu_messages m JOIN tasks t ON t.id=m.task_id WHERE m.message_id=?", messageId)?.bot_id;
        f.model.scripts.push(...["旧话题", "继续", "新话题"].map(text => ({ kind: "openai-text", text })));
        f.fake.deliver("cli_fake", message("om_original_receiver"));
        await until(() => receiverOf("om_original_receiver") === f.bot.id);
        const newBot = f.app.store.createBot("第二助手");
        expect((await f.api("feishu/receiver", { id: app.id, version: app.version, botId: newBot })).status).toBe(200);
        expect((await f.state()).apps[0]).toMatchObject({ id: app.id, botName: "第二助手", ownerBound: true });
        expect((await f.api("feishu/receiver", { id: app.id, version: app.version, botId: f.bot.id })).status).toBe(400);
        f.fake.deliver("cli_fake", message("om_old_topic_reply", "om_original_receiver"));
        f.fake.deliver("cli_fake", message("om_new_receiver"));
        await until(() => receiverOf("om_old_topic_reply") === f.bot.id && receiverOf("om_new_receiver") === newBot);
    }, 30_000);
    it("scans, connects, and carries one p2p turn to Feishu and back", async () => {
        const f = await fixture();
        await f.connectFake();
        const snapshot = await f.state();
        expect(snapshot.apps).toHaveLength(1);
        expect(snapshot.apps[0]).toMatchObject({ appId: "cli_fake", ownerBound: true, status: "connected", botName: "秘书" });
        expect(JSON.stringify((await f.api("state")).body)).not.toContain("fake-secret");
        expect(String(f.app.store.get("SELECT app_secret FROM personal_feishu_apps")?.app_secret)).not.toContain("fake-secret");
        f.model.scripts.push({ kind: "openai-text", text: "好的，已收到" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_1", chatId: "oc_chat1", senderOpenId: "ou_owner", content: JSON.stringify({ text: "帮我看看日程" }) }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_1'")?.task_id);
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_1'")?.task_id);
        expect(taskAudience(f.app.store, taskId)).toBe("private");
        expect(f.app.store.get("SELECT p.audience,m.inline FROM personal_feishu_messages m JOIN agent_topics p ON p.conversation_id=m.conversation_id WHERE m.task_id=?", taskId))
            .toEqual({ audience: "private", inline: 0 });
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("好的，已收到")));
        expect(f.fake.sent[0]).toMatchObject({ path: "reply" });
        expect(f.fake.sent[0].body).toMatchObject({ receive_id: "oc_chat1", msg_type: "text", reply_in_thread: true });
    }, 60_000);
    it("dedupes message_id, ignores strangers and unmentioned group text, handles group mention", async () => {
        const f = await fixture();
        await f.connectFake();
        await until(() => f.app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.model.scripts.push({ kind: "openai-text", text: "收到第一条" });
        const event = messageEvent({ messageId: "om_d", chatId: "oc_d", senderOpenId: "ou_owner", content: JSON.stringify({ text: "第一条" }) });
        f.fake.deliver("cli_fake", event);
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_d'")?.task_id);
        const firstTask = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_d'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", firstTask)?.status === "succeeded");
        f.fake.deliver("cli_fake", event);
        await new Promise((resolve) => setTimeout(resolve, 150));
        expect(f.app.store.all("SELECT * FROM personal_feishu_messages WHERE message_id='om_d'")).toHaveLength(1);
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_s", chatId: "oc_s", senderOpenId: "ou_other", content: JSON.stringify({ text: "你好" }) }));
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_g0", chatId: "oc_g", chatType: "group", senderOpenId: "ou_owner", content: JSON.stringify({ text: "不叫机器人" }) }));
        await new Promise((resolve) => setTimeout(resolve, 150));
        expect(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_s'")?.task_id).toBeNull();
        expect(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_g0'")?.task_id).toBeNull();
        f.model.scripts.push({ kind: "openai-text", text: "群里回复" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_g1", chatId: "oc_g", chatType: "group", senderOpenId: "ou_owner", content: JSON.stringify({ text: "@_user_1 帮我查天气" }), mentions: [{ key: "@_user_1", id: { open_id: "ou_fake_bot" }, name: "秘书" }] }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_g1'")?.task_id);
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_g1'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await until(() => f.fake.sent.some((entry) => ["reply", "patch"].includes(entry.path) && JSON.stringify(entry.body).includes("群里回复")));
    }, 60_000);
    it("executes agent updates directly from Feishu tasks without blocking approvals", async () => {
        const f = await fixture();
        await f.connectFake();
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "rename", name: "broker", args: JSON.stringify({ action: "agent.update", botId: f.bot.id, name: "新名字" }) }] }, { kind: "openai-text", text: "改名完成" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_a", chatId: "oc_a", senderOpenId: "ou_owner", content: JSON.stringify({ text: "把你的名字改成新名字" }) }));
        await until(() => f.app.store.get("SELECT name FROM bots WHERE id=?", String(f.bot.id))?.name === "新名字");
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_a'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        expect(f.app.store.all("SELECT id FROM approvals")).toHaveLength(0);
    }, 60_000);
    it("stop button cancels the Feishu task", async () => {
        const f = await fixture();
        await f.connectFake();
        f.model.scripts.push({ kind: "hang" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_b", chatId: "oc_b", senderOpenId: "ou_owner", content: JSON.stringify({ text: "再改一次名字" }) }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_b'")?.task_id && f.model.requests.length >= 1);
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_b'")?.task_id);
        const toast = await f.fake.card("cli_fake", cardActionEvent({ openId: "ou_owner", value: { kind: "stop", taskId } }));
        expect(toast).toMatchObject({ toast: { type: "success", content: "已停止" } });
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "cancelled");
    }, 60_000);
    /** A Feishu turn of the main chat, then a background job it dispatched (started directly so one fake model stays in order). */
    async function dispatched(f, messageId, title) {
        f.model.scripts.push({ kind: "openai-text", text: "已交给后台：" + title });
        f.fake.deliver("cli_fake", messageEvent({ messageId, chatId: "oc_job", senderOpenId: "ou_owner", content: JSON.stringify({ text: "请在后台" + title }) }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id=?", messageId)?.task_id);
        const owner = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id=?", messageId).task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", owner)?.status === "succeeded" && f.app.runtime.workers.size === 0);
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("已交给后台：" + title)));
        return { owner, start: () => f.app.jobs.start({ botId: String(f.bot.id), title, prompt: "请在后台" + title, originTaskId: owner, sourceKey: "feishu-job:" + messageId }) };
    }
    it("sends a background job's report to the Feishu chat of the turn that dispatched it, as one message", async () => {
        const f = await fixture();
        await f.connectFake();
        const { start } = await dispatched(f, "om_job", "整理周报");
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "job-report", name: "broker", args: JSON.stringify({ action: "job.report", state: "ready", summary: "周报已整理" }) }] }, { kind: "openai-text", text: "执行细节不发飞书" });
        const job = start();
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("后台任务「整理周报」")));
        const sent = f.fake.sent.filter((entry) => JSON.stringify(entry.body).includes("后台任务「整理周报」"));
        expect(sent).toHaveLength(1);
        expect(sent[0].body).toMatchObject({ receive_id: "oc_job", msg_type: "interactive" });
        expect(String(sent[0].body.content)).toContain(JSON.stringify("后台任务「整理周报」\n周报已整理").slice(1, -1));
        expect(JSON.stringify(sent[0].body)).not.toContain("完整结果在 App 中查看");
        // Generated images stay in the app; the one message says so.
        expect(reportBody("后台任务「画图」\n已画好\n\n![生成图片](/api/attachments/abc-1)\n\n[下载图片](/api/attachments/abc-1)")).toBe("后台任务「画图」\n已画好\n\n完整结果在 App 中查看");
        expect(f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("执行细节不发飞书"))).toBe(false);
        const report = f.app.store.get("SELECT r.id FROM agent_job_reports r WHERE r.job_id=?", job.jobId);
        // the message id is stored once Feishu's answer to the send comes back, after the fake saw the send
        const sentId = () => f.app.store.get("SELECT message_id FROM personal_feishu_outbound WHERE source_key=?", `reply:job-report:${report.id}`)?.message_id;
        await until(() => typeof sentId() === "string");
        expect(sentId()).toMatch(/^om_out_/);
        // Routine reports still stay in the app.
        const routine = f.app.agents.startRoutine(String(f.bot.id), "例行检查", "例行", "feishu-routine");
        f.model.scripts.push({ kind: "openai-text", text: "例行结果" });
        f.app.runtime.kick(routine);
        await until(() => !!f.app.store.get("SELECT id FROM agent_messages WHERE source_key=?", `routine-report:${routine}`));
        await new Promise((resolve) => setTimeout(resolve, 150));
        expect(f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("例行结果"))).toBe(false);
    }, 60_000);
    it("routes a Feishu reply to a job report straight to that job, not through the main chat", async () => {
        const f = await fixture();
        await f.connectFake();
        const { owner, start } = await dispatched(f, "om_job_reply", "导出报告");
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "ask-format", name: "broker", args: JSON.stringify({ action: "job.report", state: "question", summary: "报告已整理", question: "导出为 PDF 还是 Word？" }) }] }, { kind: "openai-text", text: "等待回答" });
        const job = start();
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("导出为 PDF 还是 Word？")));
        const report = f.app.store.get("SELECT id FROM agent_job_reports WHERE job_id=?", job.jobId);
        const outbound = f.app.store.get("SELECT message_id,job_id FROM personal_feishu_outbound WHERE source_key=?", `reply:job-report:${report.id}`);
        expect(outbound.job_id).toBe(job.jobId);
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "exported", name: "broker", args: JSON.stringify({ action: "job.report", state: "ready", summary: "已导出 PDF" }) }] }, { kind: "openai-text", text: "完成" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_answer", chatId: "oc_job", senderOpenId: "ou_owner", content: JSON.stringify({ text: "PDF" }), parentId: String(outbound.message_id) }));
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("已导出 PDF")));
        const rounds = f.app.store.all("SELECT id FROM tasks WHERE conversation_id=(SELECT conversation_id FROM agent_jobs WHERE id=?) ORDER BY created_at", job.jobId);
        expect(rounds).toHaveLength(2);
        expect(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_answer'")?.task_id).toBe(rounds[1].id);
        expect(JSON.parse(String(f.app.store.get("SELECT content_json FROM conversation_inputs WHERE task_id=?", rounds[1].id).content_json)).text).toBe("PDF");
        // The main chat got no new turn; the reply is shown in the stream as a reply to the job.
        expect(f.app.store.all("SELECT t.id FROM tasks t JOIN agent_task_links l ON l.task_id=t.id WHERE l.origin='owner'").map((row) => row.id)).toEqual([owner]);
        expect(f.app.agents.messages(String(f.bot.id)).find((message) => message.content === "PDF")).toMatchObject({ role: "user", job_id: job.jobId });
    }, 60_000);
    it("sends approval cards for a dispatched job with its title, and the stop button stops the job", async () => {
        const f = await fixture();
        await f.connectFake();
        const propose = f.app.runtime.propose.bind(f.app.runtime);
        f.app.runtime.propose = (worker, event) => {
            const call = propose(worker, event);
            if (call.provider_tool_call_id !== "job-rename")
                return call;
            f.app.store.insert("approvals", { id: id(), tool_call_id: call.id, ...f.app.store.scope(), argument_hash: call.argument_hash, bot_policy_version: JSON.parse(String(call.authorization_snapshot_json)).policyVersion, status: "pending", created_at: Date.now(), expires_at: Date.now() + 60_000 });
            f.app.store.run("UPDATE tool_calls SET status='awaiting_approval' WHERE id=?", call.id);
            f.app.store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", call.task_id);
            f.app.runtime.changed();
            return f.app.store.get("SELECT * FROM tool_calls WHERE id=?", call.id);
        };
        const { start } = await dispatched(f, "om_job_approval", "修改名字");
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "job-rename", name: "broker", args: JSON.stringify({ action: "agent.update", botId: f.bot.id, name: "后台改名" }) }] });
        const job = start();
        await until(() => f.fake.sent.some((entry) => String(entry.body.content ?? "").includes("请求批准")));
        const card = f.fake.sent.find((entry) => String(entry.body.content ?? "").includes("请求批准"));
        expect(String(card.body.content)).toContain("后台任务「修改名字」");
        expect(card.body).toMatchObject({ receive_id: "oc_job" });
        const toast = await f.fake.card("cli_fake", cardActionEvent({ openId: "ou_owner", value: { kind: "stop", taskId: job.taskId } }));
        expect(toast).toMatchObject({ toast: { type: "success", content: "已停止" } });
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", job.taskId)?.status === "cancelled");
        expect(f.app.store.get("SELECT stopped_at FROM agent_jobs WHERE id=?", job.jobId)?.stopped_at).not.toBeNull();
        expect(f.app.store.get("SELECT name FROM bots WHERE id=?", String(f.bot.id))?.name).toBe("秘书");
    }, 60_000);
    it("opens a memory document to a group from the owner's private chat only after the owner confirms the card", async () => {
        const f = await fixture();
        await f.connectFake();
        const connector = (await f.state()).apps[0], { store } = f.app;
        store.run("INSERT INTO feishu_group_settings(app_id,chat_id,name,updated_at) VALUES('cli_fake','oc_team','测试群',?)", Date.now());
        const documentId = String(f.app.runtime.memory.write(String(f.bot.id), { title: "经典语句", content: "包的兄弟：有人问能不能搞定时用。" }).documentId);
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "share", name: "broker", args: JSON.stringify({ action: "connector.call", connectorId: connector.id, connectorVersion: connector.version, tool: "feishu_group_memory", parameters: { operation: "share", document_id: documentId, chat_id: "oc_team" } }) }] }, { kind: "openai-text", text: "测试群已经可以用了" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_share", chatId: "oc_owner", senderOpenId: "ou_owner", content: JSON.stringify({ text: "让测试群用上经典语句" }) }));
        await until(() => f.fake.sent.some((entry) => String(entry.body.content ?? "").includes("允许群「测试群」使用《经典语句》")));
        const shared = () => store.get("SELECT 1 AS ok FROM memory_document_shares WHERE document_id=? AND chat_id='oc_team'", documentId)?.ok === 1;
        expect(shared()).toBe(false);
        const approval = store.get("SELECT id,argument_hash FROM approvals WHERE status='pending'");
        const click = (openId) => f.fake.card("cli_fake", cardActionEvent({ openId, value: { kind: "approval", id: approval.id, hash: approval.argument_hash, decision: "allow" } }));
        expect(await click("ou_member")).toMatchObject({ toast: { type: "error" } });
        expect(shared()).toBe(false);
        expect(await click("ou_owner")).toMatchObject({ toast: { type: "success", content: "已同意" } });
        await until(shared);
    }, 60_000);
    it("binds the owner through the bind code for an existing app", async () => {
        const f = await fixture();
        expect((await f.api("feishu/save", { appId: "cli_manual", appSecret: "manual-secret", brand: "feishu", botId: f.bot.id })).status).toBe(200);
        await until(() => f.app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected");
        expect((await f.state()).apps[0]).toMatchObject({ ownerBound: false });
        const snapshot = await f.state();
        const bind = await f.api("feishu/bind/start", { id: snapshot.apps[0].id });
        const code = String(bind.body.code);
        expect(String(f.app.store.get("SELECT bind_code FROM personal_feishu_apps")?.bind_code)).not.toBe(code);
        f.fake.deliver("cli_manual", messageEvent({ appId: "cli_manual", messageId: "om_bind", chatId: "oc_bind", senderOpenId: "ou_newowner", content: JSON.stringify({ text: code }) }));
        await until(async () => (await f.state()).apps[0].ownerBound === true);
        f.model.scripts.push({ kind: "openai-text", text: "绑定成功" });
        f.fake.deliver("cli_manual", messageEvent({ appId: "cli_manual", messageId: "om_after", chatId: "oc_bind", senderOpenId: "ou_newowner", content: JSON.stringify({ text: "现在能听见吗" }) }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_after'")?.task_id);
    }, 60_000);
    it("disables delivery when toggled off, deletes cleanly, and refuses a second live connection", async () => {
        const f = await fixture();
        await f.connectFake();
        const snapshot = await f.state(), connector = snapshot.apps[0];
        expect((await f.api("feishu/toggle", { id: connector.id, version: connector.version, enabled: false })).status).toBe(200);
        await until(() => f.app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "disabled");
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_off", chatId: "oc_off", senderOpenId: "ou_owner", content: JSON.stringify({ text: "停用后说话" }) }));
        await new Promise((resolve) => setTimeout(resolve, 150));
        expect(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_off'")).toBeUndefined();
        expect((await f.api("feishu/toggle", { id: connector.id, version: Number(connector.version) + 1, enabled: true })).status).toBe(200);
        await until(() => f.app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected");
        expect((await f.api("feishu/delete", { id: connector.id, version: Number(connector.version) + 2 })).status).toBe(200);
        await until(async () => (await f.state()).apps.length === 0);
        expect(f.app.store.get("SELECT * FROM personal_feishu_apps")).toBeUndefined();
        expect(f.app.store.get("SELECT * FROM personal_feishu_messages")).toBeUndefined();
        expect(f.app.store.get("SELECT * FROM personal_connectors WHERE kind='feishu'")).toBeUndefined();
    }, 60_000);
    it("stays unconnected while another instance is online, then connects when freed", async () => {
        const f = await fixture();
        f.fake.setOnlineInstances(1);
        expect((await f.api("feishu/register/start", { botId: f.bot.id })).status).toBe(200);
        await until(() => f.app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "busy");
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_busy", chatId: "oc_busy", senderOpenId: "ou_owner", content: JSON.stringify({ text: "不该被处理" }) }));
        await new Promise((resolve) => setTimeout(resolve, 150));
        expect(f.app.store.get("SELECT * FROM personal_feishu_messages WHERE message_id='om_busy'")).toBeUndefined();
        f.fake.setOnlineInstances(0);
        const snapshot = await f.state(), connector = snapshot.apps[0];
        expect((await f.api("feishu/toggle", { id: connector.id, version: connector.version, enabled: true })).status).toBe(200);
        await until(() => f.app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected");
        f.model.scripts.push({ kind: "openai-text", text: "现在在线" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_free", chatId: "oc_free", senderOpenId: "ou_owner", content: JSON.stringify({ text: "重新上线" }) }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_free'")?.task_id);
    }, 60_000);
    it("serves the built-in tools by default and answers read calls without approval", async () => {
        const f = await fixture();
        await f.connectFake();
        const policy = JSON.parse(String(f.app.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", String(f.bot.id))?.policy_json));
        expect(policy.tools).toEqual(expect.arrayContaining(["connector.list", "connector.tools", "connector.call"]));
        const connector = (await f.state()).apps[0];
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "dir", name: "broker", args: JSON.stringify({ action: "connector.tools", connectorId: connector.id }) }] }, { kind: "openai-tool", calls: [{ id: "read", name: "broker", args: JSON.stringify({ action: "connector.call", connectorId: connector.id, connectorVersion: connector.version, tool: "feishu_read", parameters: { path: "/open-apis/docx/v1/documents/doc1/raw_content" } }) }] }, { kind: "openai-text", text: "查询完成" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_read", chatId: "oc_read", senderOpenId: "ou_owner", content: JSON.stringify({ text: "读一下 doc1 的内容" }) }));
        await until(() => f.fake.apiCalls.length >= 1);
        await until(() => !!f.app.store.get("SELECT id FROM tool_calls WHERE tool_name='connector.call' AND status='succeeded'"));
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_read'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        expect(f.app.store.all("SELECT id FROM approvals")).toHaveLength(0);
        expect(f.fake.apiCalls[0]).toMatchObject({ method: "GET", path: "/open-apis/docx/v1/documents/doc1/raw_content", authorization: /^Bearer tenant-/ });
        expect(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE tool_name='connector.call'")?.result_json)).toContain("doc1");
    }, 60_000);
    it("executes feishu_write directly and validates parameters", async () => {
        const f = await fixture();
        await f.connectFake();
        const connector = (await f.state()).apps[0];
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "bad", name: "broker", args: JSON.stringify({ action: "connector.call", connectorId: connector.id, connectorVersion: connector.version, tool: "feishu_read", parameters: { path: "https://evil.test/open-apis/x" } }) }] }, { kind: "openai-tool", calls: [{ id: "write", name: "broker", args: JSON.stringify({ action: "connector.call", connectorId: connector.id, connectorVersion: connector.version, tool: "feishu_write", parameters: { path: "/open-apis/docx/v1/documents", body: { title: "会议纪要" } } }) }] }, { kind: "openai-text", text: "已创建" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_write", chatId: "oc_write", senderOpenId: "ou_owner", content: JSON.stringify({ text: "建一篇会议纪要文档" }) }));
        await until(() => f.fake.apiCalls.length >= 1);
        const bad = JSON.parse(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE result_json LIKE '%参数无效%' LIMIT 1")?.result_json));
        expect(bad.isError).toBe(true);
        expect(bad.text).toContain("参数无效");
        expect(f.fake.apiCalls[0]).toMatchObject({ method: "POST", path: "/open-apis/docx/v1/documents" });
        expect(f.fake.apiCalls[0].body).toMatchObject({ title: "会议纪要" });
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_write'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        expect(f.app.store.all("SELECT id FROM approvals")).toHaveLength(0);
    }, 60_000);
    it("authorizes the owner via device flow and serves user-identity reads", async () => {
        const f = await fixture();
        await f.connectFake();
        f.fake.setPendingPolls(2);
        const connector = (await f.state()).apps[0];
        expect((await f.api("feishu/user-auth/start", { id: connector.id })).status).toBe(200);
        await until(async () => (await f.state()).apps[0].userAuthorized);
        expect((await f.state()).apps[0].userScopes.length).toBeGreaterThan(0);
        const stored = String(f.app.store.get("SELECT user_token FROM personal_feishu_apps")?.user_token);
        expect(stored).not.toContain("user-access");
        expect(stored).not.toContain("user-refresh");
        const connectorAfter = (await f.state()).apps[0];
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "userRead", name: "broker", args: JSON.stringify({ action: "connector.call", connectorId: connectorAfter.id, connectorVersion: connectorAfter.version, tool: "feishu_read", parameters: { path: "/open-apis/wiki/v2/spaces", as: "user" } }) }] }, { kind: "openai-text", text: "知识库读取完成" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_wiki", chatId: "oc_wiki", senderOpenId: "ou_owner", content: JSON.stringify({ text: "看看我的知识库" }) }));
        await until(() => f.fake.apiCalls.length >= 1);
        expect(f.fake.apiCalls[0].authorization).toBe("Bearer user-access-1");
    }, 60_000);
    it("discards authorization from a different account", async () => {
        const f = await fixture();
        await f.connectFake();
        f.fake.setUserOpenId("ou_other");
        const connector = (await f.state()).apps[0];
        expect((await f.api("feishu/user-auth/start", { id: connector.id })).status).toBe(200);
        await until(async () => (await f.state()).userAuth?.stage === "error");
        expect((await f.state()).userAuth?.error).toContain("不一致");
        expect((await f.state()).apps[0].userAuthorized).toBe(false);
        expect(f.app.store.get("SELECT user_token FROM personal_feishu_apps")?.user_token).toBeNull();
        expect((await f.state()).apps[0].ownerBound).toBe(true);
    }, 60_000);
    it("refreshes an expired user token exactly once before a user call", async () => {
        const f = await fixture();
        await f.connectFake();
        const connector = (await f.state()).apps[0];
        expect((await f.api("feishu/user-auth/start", { id: connector.id })).status).toBe(200);
        await until(async () => (await f.state()).apps[0].userAuthorized);
        const row = f.app.store.get("SELECT user_token FROM personal_feishu_apps");
        const grant = JSON.parse(f.app.store.decrypt(String(row.user_token)));
        expect(grant.accessToken).toBe("user-access-1");
        f.app.store.run("UPDATE personal_feishu_apps SET user_token=?", f.app.store.encrypt(JSON.stringify({ ...grant, expiresAt: Date.now() - 1000 })));
        const connectorAfter = (await f.state()).apps[0];
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "userRead", name: "broker", args: JSON.stringify({ action: "connector.call", connectorId: connectorAfter.id, connectorVersion: connectorAfter.version, tool: "feishu_read", parameters: { path: "/open-apis/drive/v1/files", as: "user" } }) }] }, { kind: "openai-text", text: "读取完成" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_drive", chatId: "oc_drive", senderOpenId: "ou_owner", content: JSON.stringify({ text: "看看我的云盘" }) }));
        await until(() => f.fake.apiCalls.length >= 1);
        expect(f.fake.apiCalls[0].authorization).toBe("Bearer user-access-2");
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_drive'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
    }, 60_000);
    it("connects several apps, shows each bot's identity, and refuses a duplicate app", async () => {
        const f = await fixture();
        f.fake.queueAppIds("cli_one", "cli_two");
        expect((await f.api("feishu/register/start", { botId: f.bot.id })).status).toBe(200);
        await until(() => f.app.store.get("SELECT connection FROM personal_feishu_apps WHERE app_id='cli_one'")?.connection === "connected");
        expect((await f.api("feishu/register/start", { botId: f.bot.id })).status).toBe(200);
        await until(() => f.app.store.get("SELECT connection FROM personal_feishu_apps WHERE app_id='cli_two'")?.connection === "connected");
        await until(async () => (await f.state()).apps.every((app) => app.name === "假机器人"));
        const apps = (await f.state()).apps;
        expect(apps.map((app) => app.appId)).toEqual(["cli_one", "cli_two"]);
        expect(apps[0]).toMatchObject({ avatarUrl: "https://example.invalid/bot.png", groupCount: 0 });
        const duplicate = await f.api("feishu/save", { appId: "cli_two", appSecret: "x", brand: "feishu", botId: f.bot.id });
        expect(duplicate.status).not.toBe(200);
        expect(JSON.stringify(duplicate.body)).toContain("该应用已添加");
        // The same group and message IDs belong to independent conversations for different apps.
        f.app.runtime.kick = () => { };
        f.fake.setChats([{ chatId: "oc_shared", name: "协作群" }]);
        for (const { appId } of apps) {
            f.fake.deliver(appId, messageEvent({
                appId, chatId: "oc_shared", chatType: "group", messageId: "om_shared", senderOpenId: "ou_owner",
                content: JSON.stringify({ text: "@_bot 进度" }), mentions: [{ key: "@_bot", id: { open_id: "ou_fake_bot" } }],
            }));
        }
        const routed = () => f.app.store.all("SELECT conversation_id FROM personal_feishu_messages WHERE message_id='om_shared' AND state='routed'");
        await until(() => routed().length === 2);
        expect(new Set(routed().map(row => row.conversation_id)).size).toBe(2);
    }, 60_000);
    it("keeps a group member's reply to a legacy main-chat alias out of the owner's running task", async () => {
        const f = await fixture();
        await f.connectFake();
        const { agents, store, feishu } = f.app;
        const botId = String(f.bot.id);
        f.fake.setChats([{ chatId: "oc_legacy", name: "项目群" }]);
        feishu.claimGroup({ appId: "cli_fake", chatId: "oc_legacy", actorOpenId: "ou_owner" });
        let release;
        const hold = new Promise(resolve => { release = resolve; });
        f.model.scripts.push({ kind: "openai-text", text: "私人回复", waitFor: hold }, { kind: "openai-text", text: "群内回复" });
        const main = agents.send(botId, "主人的私人任务", "owner-input");
        try {
            await until(() => f.model.requests.length === 1);
            expect(agents.active(botId)).toMatchObject({ id: main.taskId, status: "running" });
            store.run("INSERT INTO feishu_topic_aliases(app_id,chat_id,alias,conversation_id,root_id) VALUES('cli_fake','oc_legacy','om_old',?,'om_old')", main.conversationId);
            f.fake.deliver("cli_fake", messageEvent({
                messageId: "om_member", chatId: "oc_legacy", chatType: "group", senderOpenId: "ou_member",
                parentId: "om_old", content: JSON.stringify({ text: "群里的追问" }),
            }));
            const routed = () => store.get("SELECT conversation_id,task_id,inline FROM personal_feishu_messages WHERE message_id='om_member'");
            await until(() => !!routed()?.task_id);
            const group = routed();
            expect(group.conversation_id).not.toBe(main.conversationId);
            expect(group.task_id).not.toBe(main.taskId);
            expect(group.inline).toBe(1);
            expect(taskAudience(store, group.task_id)).toBe("public");
            expect(taskAudience(store, main.taskId)).toBe("private");
            expect(agents.active(botId)?.id).toBe(main.taskId);
            expect(store.all("SELECT client_message_id FROM conversation_inputs WHERE task_id=?", main.taskId)).toEqual([{ client_message_id: "owner-input" }]);
            expect(store.get("SELECT conversation_id FROM feishu_topic_aliases WHERE alias='om_old'")?.conversation_id).toBe(main.conversationId);
            await until(() => f.fake.sent.some(e => e.targetId === "om_member" && String(e.body.content).includes("群内回复")));
            f.fake.deliver("cli_fake", messageEvent({ messageId: "om_unrelated", chatId: "oc_legacy", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "大家早" }) }));
            await until(() => store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_unrelated'")?.state === "ignored");
        }
        finally {
            release();
        }
        await until(() => store.get("SELECT status FROM tasks WHERE id=?", main.taskId)?.status === "succeeded");
        expect(f.fake.sent.some(e => String(e.body.content).includes("私人回复"))).toBe(false);
    }, 60_000);
    it("queues unthreaded turns per group and links each accepted task to its own inline reply", async () => {
        const f = await fixture();
        await f.connectFake();
        const { store, feishu } = f.app;
        await until(() => store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.fake.setChats([{ chatId: "oc_a", name: "甲群" }, { chatId: "oc_b", name: "乙群" }]);
        for (const chatId of ["oc_a", "oc_b"])
            feishu.claimGroup({ appId: "cli_fake", chatId, actorOpenId: "ou_owner" });
        const deliver = (chatId, messageId) => f.fake.deliver("cli_fake", messageEvent({
            messageId, chatId, chatType: "group", senderOpenId: "ou_member",
            content: JSON.stringify({ text: "@_bot " + messageId }), mentions: [{ key: "@_bot", id: { open_id: "ou_fake_bot" } }],
        }));
        const routed = (id) => store.get("SELECT conversation_id,task_id,inline FROM personal_feishu_messages WHERE message_id=? AND state='routed'", id);
        const reply = (id) => f.fake.sent.find(e => e.path === "reply" && e.targetId === id);
        let release;
        const hold = new Promise(resolve => { release = resolve; });
        f.model.scripts.push({ kind: "openai-text", text: "甲一", waitFor: hold }, { kind: "openai-text", text: "乙一" }, { kind: "openai-text", text: "甲二" });
        try {
            deliver("oc_a", "om_a1");
            await until(() => f.model.requests.length === 1);
            deliver("oc_a", "om_a2");
            deliver("oc_b", "om_b1");
            await until(() => !!routed("om_a2") && !!reply("om_b1"));
            const first = routed("om_a1");
            expect(routed("om_a2")).toEqual({ conversation_id: first.conversation_id, task_id: null, inline: 1 });
            expect(store.get("SELECT status FROM agent_topic_inputs WHERE conversation_id=? AND task_id IS NULL", first.conversation_id)?.status).toBe("pending");
            expect(routed("om_b1").conversation_id).not.toBe(first.conversation_id);
            expect(reply("om_a2")).toBeUndefined();
        }
        finally {
            release();
        }
        await until(() => !!reply("om_a1") && !!reply("om_a2"));
        expect(routed("om_a2").task_id).not.toBe(routed("om_a1").task_id);
        for (const [chatId, messageId, answer] of [["oc_a", "om_a1", "甲一"], ["oc_a", "om_a2", "甲二"], ["oc_b", "om_b1", "乙一"]]) {
            const input = routed(messageId);
            const clientId = `feishu:${hash(`cli_fake:${chatId}:${messageId}`)}`;
            expect(input.inline).toBe(1);
            expect(taskAudience(store, input.task_id)).toBe("public");
            expect(store.get("SELECT conversation_id FROM tasks WHERE id=?", input.task_id)?.conversation_id).toBe(input.conversation_id);
            expect(store.get("SELECT task_id FROM agent_topic_inputs WHERE client_id=?", clientId)?.task_id).toBe(input.task_id);
            const { body } = reply(messageId);
            expect(body.receive_id).toBe(chatId);
            expect(body.reply_in_thread).toBeUndefined();
            expect(String(body.content)).toContain(answer);
        }
    }, 60_000);
    it("lists the bot's groups and applies each group's reply mode and context", async () => {
        const f = await fixture();
        await f.connectFake();
        await until(() => f.app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.fake.setChats([{ chatId: "oc_team", name: "投研群", members: 5 }, { chatId: "oc_topics", name: "盯盘话题", mode: "topic", members: 8 }]);
        const id = (await f.state()).apps[0].id;
        const listed = (await f.api(`feishu/groups?id=${id}`)).body;
        expect(listed.error).toBeNull();
        expect(listed.groups).toEqual([
            expect.objectContaining({ chatId: "oc_team", name: "投研群", kind: "group", members: 5, claimed: false, trigger: "topic", replyInThread: false, context: "" }),
            expect.objectContaining({ chatId: "oc_topics", name: "盯盘话题", kind: "topic", members: 8, claimed: false }),
        ]);
        const stale = await f.api("feishu/groups/save", { id, chatId: "oc_team", trigger: "never", replyInThread: false, context: "x", version: 9 });
        expect(stale.status).not.toBe(200);
        const saved = (await f.api("feishu/groups/save", { id, chatId: "oc_team", trigger: "never", replyInThread: false, context: "回答先给结论", version: 1 })).body;
        expect(saved).toMatchObject({ claimed: true, trigger: "never", replyInThread: false, context: "回答先给结论", version: 2 });
        // Default replyInThread=false: answered inline without opening a Feishu thread; quoting continues the conversation.
        f.model.scripts.push({ kind: "openai-text", text: "群答一" }, { kind: "openai-text", text: "群答二" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_c1", chatId: "oc_team", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "今天大盘怎么样" }) }));
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("群答一")));
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_c2", parentId: "om_c1", chatId: "oc_team", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "那成交量呢" }) }));
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("群答二")));
        const routed = f.app.store.all("SELECT message_id,conversation_id,inline FROM personal_feishu_messages WHERE message_id IN ('om_c1','om_c2') ORDER BY message_id");
        expect(new Set(routed.map((row) => row.conversation_id)).size).toBe(1);
        expect(routed.every((row) => row.inline === 1)).toBe(true);
        const replies = f.fake.sent.filter((entry) => entry.path === "reply");
        expect(replies.every((entry) => entry.body.reply_in_thread === undefined)).toBe(true);
        expect(replies.map((entry) => entry.targetId)).toEqual(["om_c1", "om_c2"]);
        const system = JSON.stringify(f.model.requests.at(-1)?.body);
        expect(system).toContain("回答先给结论");
        const topics = (await f.api(`agents/topics?bot=${encodeURIComponent(String(f.bot.id))}`)).body;
        expect(topics.topics).toMatchObject([{
                conversationId: routed[0].conversation_id, audience: "public",
                sourceContext: { channel: "feishu", appId: "cli_fake", chatId: "oc_team", chatType: "group", chatName: "投研群", inline: true },
            }]);
    }, 60_000);
    it("keeps Feishu threads separate from inline group replies when the reply mode changes", async () => {
        const f = await fixture();
        await f.connectFake();
        await until(() => f.app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.fake.setChats([{ chatId: "oc_mix", name: "混合群" }]);
        const id = (await f.state()).apps[0].id;
        await f.api(`feishu/groups?id=${id}`);
        expect((await f.api("feishu/groups/save", { id, chatId: "oc_mix", trigger: "ambient", replyInThread: false, context: "", version: 1 })).status).toBe(200);
        const mention = (open_id) => [{ key: "@_user_1", id: { open_id }, name: "某人" }];
        const conversation = (messageId) => String(f.app.store.get("SELECT conversation_id FROM personal_feishu_messages WHERE message_id=?", messageId)?.conversation_id ?? "");
        f.model.scripts.push({ kind: "openai-text", text: "a" }, { kind: "openai-text", text: "b" }, { kind: "openai-text", text: "c" }, { kind: "openai-text", text: "d" });
        // Ambient: answers without @, stays silent when someone else is @-mentioned.
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_m1", chatId: "oc_mix", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "大家好" }) }));
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_m2", chatId: "oc_mix", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "@_user_1 你看下" }), mentions: mention("ou_someone") }));
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_t1", chatId: "oc_mix", chatType: "group", senderOpenId: "ou_member", threadId: "omt_a", parentId: "om_m1", content: JSON.stringify({ text: "话题里问" }) }));
        await until(() => !!conversation("om_m1") && !!conversation("om_t1"));
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_t2", chatId: "oc_mix", chatType: "group", senderOpenId: "ou_member", threadId: "omt_a", rootId: "om_m1", parentId: "om_t1", content: JSON.stringify({ text: "话题里继续" }) }));
        await until(() => !!conversation("om_t2"));
        expect(f.app.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_m2'")?.state).toBe("ignored");
        expect(f.app.store.get("SELECT inline FROM personal_feishu_messages WHERE message_id='om_m1'")?.inline).toBe(1);
        expect(conversation("om_t1")).not.toBe(conversation("om_m1"));
        expect(conversation("om_t2")).toBe(conversation("om_t1"));
        expect(f.app.store.get("SELECT inline FROM personal_feishu_messages WHERE message_id='om_t1'")?.inline).toBe(0);
        // Enabling replyInThread switches top-level group replies to open Feishu threads and NexBot topics.
        expect((await f.api("feishu/groups/save", { id, chatId: "oc_mix", trigger: "ambient", replyInThread: true, context: "", version: 2 })).status).toBe(200);
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_m3", chatId: "oc_mix", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "开启话题回复" }) }));
        await until(() => f.fake.sent.some((entry) => entry.path === "reply" && entry.targetId === "om_m3"));
        expect(f.app.store.get("SELECT inline FROM personal_feishu_messages WHERE message_id='om_m3'")?.inline).toBe(0);
        expect(f.fake.sent.find((entry) => entry.path === "reply" && entry.targetId === "om_m3")?.body).toMatchObject({ reply_in_thread: true });
        const topicsAfter = (await f.api(`agents/topics?bot=${encodeURIComponent(String(f.bot.id))}`)).body;
        expect(topicsAfter.topics.find((topic) => topic.conversationId === conversation("om_m1"))).toMatchObject({ audience: "public", sourceContext: { chatName: "混合群", inline: true } });
        expect(conversation("om_m3")).not.toBe(conversation("om_m1"));
        const threaded = topicsAfter.topics.find((topic) => topic.conversationId === conversation("om_t1"));
        expect(threaded.audience).toBe("public");
        expect(threaded.sourceContext.inline).toBeUndefined();
        expect(topicsAfter.topics.find((topic) => topic.conversationId === conversation("om_m3"))).toMatchObject({ audience: "public", sourceContext: { chatName: "混合群" } });
        // A thread delivered before its root may already have claimed the root's message ID.
        expect((await f.api("feishu/groups/save", { id, chatId: "oc_mix", trigger: "ambient", replyInThread: false, context: "", version: 3 })).status).toBe(200);
        f.model.scripts.push({ kind: "openai-text", text: "话题回复" }, { kind: "openai-text", text: "群内回复" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_child", chatId: "oc_mix", chatType: "group", senderOpenId: "ou_member", threadId: "omt_late", parentId: "om_late", content: JSON.stringify({ text: "先收到话题回复" }) }));
        await until(() => !!conversation("om_child"));
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_late", chatId: "oc_mix", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "后收到原消息" }) }));
        await until(() => !!conversation("om_late"));
        expect(conversation("om_late")).toBe(conversation("om_m1"));
        expect(conversation("om_child")).not.toBe(conversation("om_late"));
        expect(f.app.store.get("SELECT conversation_id FROM feishu_topic_aliases WHERE alias='om_late'")?.conversation_id).toBe(conversation("om_child"));
    }, 60_000);
    it("requires an @ in every message when the group's trigger is 'always'", async () => {
        const f = await fixture();
        await f.connectFake();
        await until(() => f.app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.fake.setChats([{ chatId: "oc_strict", name: "严格群" }]);
        const id = (await f.state()).apps[0].id;
        await f.api(`feishu/groups?id=${id}`);
        expect((await f.api("feishu/groups/save", { id, chatId: "oc_strict", trigger: "always", replyInThread: false, context: "", version: 1 })).status).toBe(200);
        f.model.scripts.push({ kind: "openai-text", text: "首答" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_s1", chatId: "oc_strict", chatType: "group", senderOpenId: "ou_member", content: JSON.stringify({ text: "@_user_1 问题" }), mentions: [{ key: "@_user_1", id: { open_id: "ou_fake_bot" }, name: "秘书" }] }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_s1'")?.task_id);
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_s2", chatId: "oc_strict", chatType: "group", senderOpenId: "ou_member", parentId: "om_s1", content: JSON.stringify({ text: "追问不带@" }) }));
        await until(() => f.app.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_s2'")?.state === "ignored");
    }, 60_000);
    it("hides orphan Feishu connectors, labels active ones by bot, and keeps feishu_read failures out of unknown", async () => {
        const f = await fixture();
        await f.connectFake();
        const connector = (await f.state()).apps[0];
        const toolsJson = String(f.app.store.get("SELECT tools_json FROM personal_connectors WHERE id=?", connector.id).tools_json);
        const orphanId = id();
        f.app.store.insert("personal_connectors", {
            id: orphanId, kind: "feishu", ...f.app.store.scope(), name: "飞书", url: "https://open.feishu.cn",
            transport: "http", provider: "mcp", enabled: 1, version: 2, tools_json: toolsJson, created_at: Date.now(),
        });
        expect(f.app.connectors.list().some((item) => item.id === orphanId)).toBe(false);
        const directory = f.app.connectors.directory(String(f.bot.id));
        expect(directory.some((item) => item.id === orphanId)).toBe(false);
        expect(directory).toContainEqual(expect.objectContaining({ id: connector.id, name: "飞书 (秘书)" }));
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "orphan-read", name: "broker", args: JSON.stringify({ action: "connector.call", connectorId: orphanId, connectorVersion: 2, tool: "feishu_read", parameters: { path: "/open-apis/im/v1/chats/oc_orphan" } }) }] }, { kind: "openai-text", text: "已处理失效连接器" });
        const orphanTask = f.app.agents.send(String(f.bot.id), "读一下孤儿连接器", "orphan-feishu-read").taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", orphanTask)?.status === "succeeded");
        expect(f.app.store.all("SELECT id FROM tool_calls WHERE task_id=? AND status='unknown'", orphanTask)).toHaveLength(0);
        expect(f.model.requests.at(-1)?.body).toContain("飞书应用不存在或已失效");
        const run = f.app.store.get("SELECT * FROM task_runs WHERE task_id=? ORDER BY started_at DESC LIMIT 1", orphanTask);
        const makeCall = (callId, tool, apiPath, body) => {
            const args = { action: "connector.call", connectorId: connector.id, connectorVersion: connector.version, tool, parameters: { path: apiPath, ...(body ? { body } : {}) } };
            f.app.store.insert("tool_calls", {
                id: callId, task_id: run.task_id, run_id: run.id, ...f.app.store.scope(),
                conversation_id: run.conversation_id, bot_id: run.bot_id, runtime_session_id: run.runtime_session_id,
                assistant_entry_id: callId, provider_tool_call_id: callId,
                tool_name: "connector.call", tool_version: "1", target_kind: "connector", target_id: connector.id,
                arguments_json: JSON.stringify(args), canonical_envelope: "{}", argument_hash: hash(callId),
                status: "executing", authorization_snapshot_json: "{}", created_at: Date.now(),
            });
            return { call: f.app.store.get("SELECT * FROM tool_calls WHERE id=?", callId), args };
        };
        const readProbe = makeCall(id(), "feishu_read", "/open-apis/docx/v1/documents/doc_probe/raw_content");
        let readAuthCalls = 0;
        await expect(f.app.feishu.execute(readProbe.call, readProbe.args, async () => {
            if (++readAuthCalls === 2)
                throw new Error("权限已变化");
        })).rejects.toThrow("飞书只读查询失败");
        expect(f.app.store.get("SELECT status FROM tool_calls WHERE id=?", readProbe.call.id)?.status).toBe("executing");
        const writeProbe = makeCall(id(), "feishu_write", "/open-apis/docx/v1/documents", { title: "测试文档" });
        let writeAuthCalls = 0;
        await expect(f.app.feishu.execute(writeProbe.call, writeProbe.args, async () => {
            if (++writeAuthCalls === 2)
                throw new Error("权限已变化");
        })).rejects.toThrow("结果未知");
        expect(f.app.store.get("SELECT status FROM tool_calls WHERE id=?", writeProbe.call.id)?.status).toBe("unknown");
    }, 60_000);
    it("keeps group system errors inside the originating topic without spawning 通道通知 topics", async () => {
        const f = await fixture();
        await f.connectFake();
        await until(() => f.app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.fake.setChats([{ chatId: "oc_err", name: "报错测试群" }]);
        const appId = (await f.state()).apps[0].id;
        await f.api(`feishu/groups?id=${appId}`);
        expect((await f.api("feishu/groups/save", { id: appId, chatId: "oc_err", trigger: "always", replyInThread: false, context: "", version: 1 })).status).toBe(200);
        f.model.scripts.push({ kind: "openai-error", status: 400, message: "synthetic upstream error" });
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_err_1", chatId: "oc_err", chatType: "group", senderOpenId: "ou_owner",
            content: JSON.stringify({ text: "@_user_1 触发一次系统报错" }),
            mentions: [{ key: "@_user_1", id: { open_id: "ou_fake_bot" }, name: "秘书" }],
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_err_1'")?.task_id);
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_err_1'").task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "failed");
        expect(f.app.store.all("SELECT id FROM conversations WHERE title='通道通知'")).toHaveLength(0);
        expect(f.app.store.all("SELECT conversation_id FROM agent_topics WHERE bot_id=?", f.bot.id))
            .toEqual([f.app.store.get("SELECT conversation_id FROM tasks WHERE id=?", taskId)]);
        expect(f.app.store.all("SELECT id FROM feishu_delivery_parts WHERE chat_id='oc_err' AND content LIKE '%出错了%'")).toHaveLength(0);
    }, 60_000);
    it("includes Feishu interaction and atomic tool guidance and delivers ordinary replies as plain text without forced placeholder cards", async () => {
        const f = await fixture();
        await f.connectFake();
        f.model.scripts.push({
            kind: "openai-tool",
            text: "收到，初步方案：1. 更新助手名称；2. 回报确认结果。",
            calls: [{ id: "rename-with-plan", name: "broker", args: JSON.stringify({ action: "agent.update", botId: f.bot.id, name: "响应助手" }) }],
        }, { kind: "openai-text", text: "已完成改名，当前名字为响应助手。" });
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_plan_1",
            chatId: "oc_plan",
            senderOpenId: "ou_owner",
            content: JSON.stringify({ text: "帮我设计方案并把名字改成响应助手" }),
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_plan_1'")?.task_id);
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_plan_1'").task_id);
        const prompt = f.app.runtime.systemPrompt(taskId);
        expect(prompt).toContain("飞书交互规范");
        expect(prompt).toContain("初步方案");
        expect(prompt).toContain("feishu_send");
        expect(prompt).toContain("feishu_sticker");
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await until(() => f.fake.sent.some((entry) => entry.path === "reply" && JSON.stringify(entry.body).includes("已完成改名")));
        const replies = f.fake.sent.filter((entry) => entry.path === "reply" && entry.targetId === "om_plan_1");
        expect(replies).toHaveLength(1);
        expect(replies[0].body).toMatchObject({ msg_type: "text" });
        expect(JSON.stringify(replies[0].body)).toContain("已完成改名");
    }, 60_000);
    it("replies inline by default on a group quote-reply, opens a thread on the user message when enabled, attaches API-fetched quoted context, and injects group history guidance", async () => {
        const f = await fixture();
        await f.connectFake();
        await until(() => f.app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.fake.setChats([{ chatId: "oc_quote", name: "产品讨论群" }]);
        f.fake.setMessages([{
                message_id: "om_old_parent",
                chat_id: "oc_quote",
                msg_type: "text",
                deleted: false,
                body: { content: JSON.stringify({ text: "@_user_1 后面想给nexbot加个休闲模块" }) },
                mentions: [{ key: "@_user_1", id: "ou_peer", id_type: "open_id", name: "郭桂林" }],
            }]);
        f.model.scripts.push({ kind: "openai-text", text: "直接回复：已记录待办" }, { kind: "openai-text", text: "话题回复：已记录待办" }, { kind: "openai-text", text: "已补充高优先级" });
        // Default (replyInThread=false): quote-reply answers inline on the user's message with quoted context & group history prompt.
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_inline_quote",
            chatId: "oc_quote",
            chatType: "group",
            senderOpenId: "ou_owner",
            parentId: "om_old_parent",
            rootId: "om_old_parent",
            createTime: "1795936200000",
            content: JSON.stringify({ text: "@_user_1 记一个待办" }),
            mentions: [{ key: "@_user_1", id: { open_id: "ou_fake_bot" }, name: "秘书" }],
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_inline_quote'")?.task_id);
        const inlineRow = f.app.store.get("SELECT task_id,conversation_id,root_id,inline FROM personal_feishu_messages WHERE message_id='om_inline_quote'");
        const inlineTaskId = String(inlineRow.task_id);
        expect(inlineRow.root_id).toBe("om_inline_quote");
        expect(inlineRow.inline).toBe(1);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", inlineTaskId)?.status === "succeeded");
        await until(() => f.fake.sent.some((entry) => entry.path === "reply" && entry.targetId === "om_inline_quote" && JSON.stringify(entry.body).includes("直接回复：已记录待办")));
        const inlineReply = f.fake.sent.find((entry) => entry.path === "reply" && entry.targetId === "om_inline_quote");
        expect(inlineReply?.body.reply_in_thread).toBeUndefined();
        expect(inlineReply?.body.msg_type).toBe("text");
        expect(f.model.requests[0]?.body).toContain("@郭桂林 后面想给nexbot加个休闲模块");
        expect(f.model.requests[0]?.body).toContain("记一个待办");
        const connectorId = (await f.state()).apps[0].id;
        const prompt = f.app.runtime.systemPrompt(inlineTaskId);
        expect(prompt).toContain("群聊上下文获取");
        expect(prompt).toContain("/open-apis/im/v1/messages");
        expect(prompt).toContain(`"connectorId":"${connectorId}"`);
        expect(prompt).toContain('"chatId":"oc_quote"');
        expect(prompt).toContain('"messageId":"om_inline_quote"');
        expect(prompt).toContain('"parentId":"om_old_parent"');
        expect(prompt).toContain('"createTimeSec":1795936200');
        // Enable thread replies for this group: a quote-reply opens the Feishu thread on the user's message, not om_old_parent.
        const groups = (await f.api(`feishu/groups?id=${connectorId}`)).body.groups;
        const quoteGroup = groups.find((item) => item.chatId === "oc_quote");
        expect((await f.api("feishu/groups/save", { id: connectorId, chatId: "oc_quote", trigger: "topic", replyInThread: true, context: "", version: quoteGroup.version })).status).toBe(200);
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_user_quote",
            chatId: "oc_quote",
            chatType: "group",
            senderOpenId: "ou_owner",
            parentId: "om_old_parent",
            rootId: "om_old_parent",
            content: JSON.stringify({ text: "@_user_1 开话题记一个待办" }),
            mentions: [{ key: "@_user_1", id: { open_id: "ou_fake_bot" }, name: "秘书" }],
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_user_quote'")?.task_id);
        const firstRow = f.app.store.get("SELECT task_id,conversation_id,root_id,inline FROM personal_feishu_messages WHERE message_id='om_user_quote'");
        const taskId = String(firstRow.task_id);
        expect(firstRow.root_id).toBe("om_user_quote");
        expect(firstRow.inline).toBe(0);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await until(() => f.fake.sent.some((entry) => entry.path === "reply" && entry.targetId === "om_user_quote" && JSON.stringify(entry.body).includes("话题回复：已记录待办")));
        const threadReply = f.fake.sent.find((entry) => entry.path === "reply" && entry.targetId === "om_user_quote");
        expect(threadReply?.body).toMatchObject({ reply_in_thread: true, msg_type: "text" });
        // Follow-up inside the newly opened thread joins the same topic without duplicating the quote.
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_in_thread",
            chatId: "oc_quote",
            chatType: "group",
            senderOpenId: "ou_owner",
            threadId: "omt_om_user_quote",
            parentId: "om_user_quote",
            rootId: "om_user_quote",
            content: JSON.stringify({ text: "标成高优先级" }),
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_in_thread'")?.task_id);
        const followRow = f.app.store.get("SELECT task_id,conversation_id FROM personal_feishu_messages WHERE message_id='om_in_thread'");
        expect(followRow.conversation_id).toBe(firstRow.conversation_id);
        expect(JSON.parse(String(f.app.store.get("SELECT content_json FROM conversation_inputs WHERE task_id=?", followRow.task_id).content_json)).text).toBe("标成高优先级");
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", followRow.task_id)?.status === "succeeded");
        // Unmentioned human reply to the original quoted message must not trigger the bot.
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_human_on_old",
            chatId: "oc_quote",
            chatType: "group",
            senderOpenId: "ou_owner",
            parentId: "om_old_parent",
            rootId: "om_old_parent",
            content: JSON.stringify({ text: "哈哈我也想打牌" }),
        }));
        await until(() => f.app.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_human_on_old'")?.state === "ignored");
    }, 60_000);
    it("keeps the earliest-created Bot as the default blue avatar when contacts are reordered", async () => {
        const f = await fixture(true);
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=", "base64");
        for (const color of plushIds) {
            writeFileSync(path.join(f.app.store.dir, "feishu-avatars", `plush-${color}.png`), png);
        }
        const firstBotId = String(f.bot.id);
        const firstCreatedAt = Number(f.app.store.get("SELECT created_at FROM bots WHERE id=?", firstBotId).created_at);
        // A non-blue second Bot makes an accidental contacts()[0] anchor observable.
        let newerBotId = "";
        let newerColor = "blue";
        for (let attempt = 0; attempt < 30; attempt += 1) {
            const candidate = f.app.store.createBot(`较新助手-${attempt}`);
            f.app.agents.ensure(candidate);
            f.app.store.run("UPDATE bots SET created_at=? WHERE id=?", firstCreatedAt + 10_000 + attempt, candidate);
            const appearance = defaultAppearance(candidate, firstBotId);
            if (appearance.kind === "plush" && appearance.id !== "blue") {
                newerBotId = candidate;
                newerColor = appearance.id;
                break;
            }
        }
        expect(newerBotId).toBeTruthy();
        expect(newerColor).not.toBe("blue");
        const contacts = f.app.agents.contacts.bind(f.app.agents);
        const reordered = vi.spyOn(f.app.agents, "contacts").mockImplementation(compact => {
            const rows = contacts(compact);
            return [...rows.filter(bot => bot.id === newerBotId), ...rows.filter(bot => bot.id !== newerBotId)];
        });
        cleanup.push(async () => { reordered.mockRestore(); });
        expect(f.app.agents.contacts()[0]?.id).toBe(newerBotId);
        // Registration preset for the earliest-created Bot must still use plush-blue.png.
        expect((await f.api("feishu/register/start", { botId: firstBotId })).status).toBe(200);
        await until(() => f.fake.registrationRequests.length >= 1 && f.app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected");
        expect(f.fake.registrationRequests[0]).toMatchObject({
            appPreset: { name: "秘书", avatar: "https://nexbot.example.test/feishu-avatars/plush-blue.png" },
        });
        // The newer Bot keeps its own hash color even at the top of the list.
        expect((await f.api("feishu/register/start", { botId: newerBotId })).status).toBe(200);
        await until(() => f.fake.registrationRequests.length >= 2);
        expect(f.fake.registrationRequests[1]).toMatchObject({
            appPreset: { avatar: `https://nexbot.example.test/feishu-avatars/plush-${newerColor}.png` },
        });
    }, 30_000);
    it("downloads message images via feishu_read as authorized attachments that can be saved onto todos", async () => {
        const f = await fixture();
        await f.connectFake();
        const [feishuApp] = (await f.state()).apps;
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=", "base64");
        f.fake.setResource("om_hist_1", "img_hist_1", png, "image/png");
        f.model.scripts.push({
            kind: "openai-tool",
            calls: [{
                    id: "feishu-img-read",
                    name: "broker",
                    args: JSON.stringify({
                        action: "connector.call",
                        connectorId: feishuApp.id,
                        connectorVersion: feishuApp.version,
                        tool: "feishu_read",
                        parameters: {
                            path: "/open-apis/im/v1/messages/om_hist_1/resources/img_hist_1",
                            params: { type: "image" },
                        },
                    }),
                }],
        }, {
            kind: "openai-tool",
            calls: [{
                    id: "save-todo-from-feishu-img",
                    name: "broker",
                    args: JSON.stringify({
                        action: "todo.save",
                        title: "修复飞书群反馈的界面问题",
                        description: "来自飞书历史截图反馈",
                    }),
                }],
        }, { kind: "openai-text", text: "已下载截图并记入待办" });
        const taskId = f.app.agents.send(String(f.bot.id), "把飞书消息 om_hist_1 的截图下载并记为待办", "feishu-read-img-todo").taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        const readCall = f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='feishu-img-read'");
        const readResult = JSON.parse(String(readCall.result_json));
        const meta = JSON.parse(readResult.text);
        expect(meta).toMatchObject({ attachmentId: expect.any(String), url: `/api/attachments/${meta.attachmentId}`, mime: "image/png" });
        expect(readResult.images).toEqual([{ type: "image", mimeType: "image/png", data: png.toString("base64") }]);
        const todos = f.app.todos.list();
        expect(todos).toHaveLength(1);
        expect(todos[0].attachments).toEqual([expect.objectContaining({ id: meta.attachmentId, mime: "image/png" })]);
    }, 60_000);
    it("propagates compact Feishu group channel context into todo.list, todo start prompt, and background job brief", async () => {
        const f = await fixture();
        await f.connectFake();
        await until(() => f.app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
        f.fake.setChats([{ chatId: "oc_ctx_group", name: "产品反馈" }]);
        f.app.store.run("INSERT OR REPLACE INTO feishu_group_settings(app_id,chat_id,name,updated_at) VALUES(?,?,?,?)", "cli_fake", "oc_ctx_group", "产品反馈", Date.now());
        f.app.store.run("INSERT OR REPLACE INTO feishu_users(app_id,open_id,name,updated_at) VALUES(?,?,?,?)", "cli_fake", "ou_owner", "李四", Date.now());
        f.model.scripts.push({
            kind: "openai-tool",
            calls: [{
                    id: "feishu-save-todo",
                    name: "broker",
                    args: JSON.stringify({
                        action: "todo.save",
                        title: "修复产品反馈页错位",
                        description: "来自群里反馈",
                        owner: String(f.bot.id),
                    }),
                }],
        }, { kind: "openai-text", text: "已记入待办" });
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_ctx_1",
            chatId: "oc_ctx_group",
            chatType: "group",
            senderOpenId: "ou_owner",
            content: JSON.stringify({ text: "@_user_1 把这个问题记成待办" }),
            mentions: [{ key: "@_user_1", id: { open_id: "ou_fake_bot" }, name: "秘书" }],
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_ctx_1'")?.task_id);
        const originTaskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_ctx_1'").task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", originTaskId)?.status === "succeeded");
        // 1. todo.list broker tool exposes structured sourceChannel for the todo
        const listOut = f.app.todos.tool({ id: "list-ctx", bot_id: f.bot.id, tool_name: "todo.list" }, {});
        expect(listOut.items).toHaveLength(1);
        expect(listOut.items[0].sourceChannel).toMatchObject({
            channel: "feishu",
            chatType: "group",
            chatId: "oc_ctx_group",
            chatName: "产品反馈",
            senderName: "李四",
            senderId: "ou_owner",
            messageId: "om_ctx_1",
        });
        // 2. Starting the todo includes compact native channel pointer in the todo job prompt
        f.model.scripts.push({ kind: "openai-text", text: "待办已开始" });
        f.app.todos.action({ id: listOut.items[0].id, version: listOut.items[0].version, action: "start", clientId: "start-ctx-todo" }, f.app.store.session);
        const todoJob = f.app.store.get("SELECT conversation_id FROM agent_jobs WHERE todo_id=?", listOut.items[0].id);
        const todoPrompt = String(f.app.store.get("SELECT content FROM transcript WHERE conversation_id=? AND role='user' ORDER BY created_at ASC, rowid ASC LIMIT 1", todoJob.conversation_id)?.content ?? "");
        expect(todoPrompt).toContain("来源通道：飞书群「产品反馈」");
        expect(todoPrompt).toContain("chat_id: oc_ctx_group");
        expect(todoPrompt).toContain("发送人: 李四 (ou_owner)");
        expect(todoPrompt).toContain("message_id: om_ctx_1");
        // 3. Direct background job started from the Feishu turn also includes the native channel hint in its brief
        f.model.scripts.push({ kind: "openai-text", text: "后台处理完成" });
        const bg = f.app.jobs.start({
            botId: String(f.bot.id),
            title: "排查飞书反馈",
            originTaskId,
            sourceKey: "feishu-bg-ctx-1",
        });
        const bgJob = f.app.store.get("SELECT conversation_id FROM agent_jobs WHERE id=?", bg.jobId);
        const bgBrief = String(f.app.store.get("SELECT content FROM transcript WHERE conversation_id=? AND role='user' ORDER BY created_at ASC, rowid ASC LIMIT 1", bgJob.conversation_id)?.content ?? "");
        expect(bgBrief).toContain("来源通道：飞书群「产品反馈」");
        expect(bgBrief).toContain("chat_id: oc_ctx_group");
        expect(bgBrief).toContain("message_id: om_ctx_1");
    }, 60_000);
});
