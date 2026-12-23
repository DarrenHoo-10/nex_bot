import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { now } from "./store.ts";
import { messageEvent, startFakeFeishu } from "./testing/fake-feishu.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
const cleanup = [];
afterEach(async () => {
    for (const close of cleanup.splice(0).reverse())
        await close();
});
async function until(check, timeoutMs = 20_000, label = "condition") {
    const end = Date.now() + timeoutMs;
    while (!check()) {
        if (Date.now() > end)
            throw new Error(`Timed out waiting for ${label}`);
        await new Promise((r) => setTimeout(r, 30));
    }
}
async function startReachable(start) {
    for (let attempt = 1;; attempt++) {
        const service = await start();
        try {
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
async function makeFixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-secrets-feishu-out-"));
    const token = "synthetic-owner-feishu-out";
    cleanup.push(() => rmSync(root, { recursive: true, force: true }));
    const fake = await startReachable(() => startFakeFeishu());
    const model = await startFakeModel();
    cleanup.push(() => fake.close(), () => model.close());
    const proxyFetch = (input, init) => fetch(String(input).replaceAll("https://open.feishu.cn", fake.origin).replaceAll("https://accounts.feishu.cn", fake.origin), init);
    const app = await startReachable(() => createPersonalApp({
        dir: root,
        key: randomBytes(32),
        token,
        identity: false,
        memoryRuntime: false,
        hostDevice: false,
        feishu: { registerApp: fake.registerApp, transport: fake.createTransport, fetchImpl: proxyFetch },
    }));
    cleanup.push(() => app.close());
    app.store.saveConfig({ provider: "openai", endpoint: model.origin + "/v1", model: "fixture", apiKey: "synthetic-only" });
    const botId = app.store.createBot("飞书出站测试助手");
    const started = await fetch(app.origin + "/api/feishu/register/start", {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ botId }),
    });
    expect(started.status).toBe(200);
    await until(() => app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected");
    await until(() => app.store.get("SELECT bot_open_id FROM personal_feishu_apps")?.bot_open_id === "ou_fake_bot");
    return { app, fake, model, botId };
}
/** Text of a plain-text message the fake received; parsing proves the text JSON survived intact. */
function plainText(body) {
    expect(body.msg_type).toBe("text");
    const parsed = JSON.parse(String(body.content));
    return parsed.text;
}
/** Card text of a message the fake received; parsing proves the card JSON survived intact. */
function cardText(body) {
    const card = JSON.parse(String(body.content));
    expect(card.elements[0].tag).toBe("div");
    expect(card.elements[0].text.tag).toBe("lark_md");
    return card.elements[0].text.content;
}
function insertTask(f, taskId, botId, conversationId) {
    f.app.store.insert("tasks", {
        id: taskId,
        ...f.app.store.scope(),
        conversation_id: conversationId,
        bot_id: botId,
        initiated_by_session_id: f.app.store.session,
        authorized_session_id: f.app.store.session,
        objective: taskId,
        status: "running",
        legacy_max_model_calls: 1,
        legacy_max_tool_calls: 1,
        legacy_token_budget: 1,
        legacy_deadline_at: Date.now() + 60_000,
        created_at: Date.now(),
    });
}
/** Records `parentTaskId` delegating to a running sub-assistant task, as agent.delegate does. */
function delegate(f, parentTaskId, parentBot, parentConv) {
    const childBot = f.app.store.createBot(`子助手-${randomUUID().slice(0, 6)}`, "test");
    const childConv = f.app.store.createConversation(childBot, "委派子对话");
    const childTask = `child-${randomUUID()}`;
    insertTask(f, childTask, childBot, childConv);
    const runtimeSession = String(f.app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", parentConv).id);
    const connection = f.app.store.defaultConnection();
    const runId = `run-${randomUUID()}`, callId = `call-${randomUUID()}`;
    f.app.store.insert("task_runs", {
        id: runId, task_id: parentTaskId, ...f.app.store.scope(), conversation_id: parentConv, bot_id: parentBot, runtime_session_id: runtimeSession,
        run_no: 1, worker_instance_id: "w-test", model_connection_id: connection.id, model_connection_version: connection.version, model_id: "fixture",
        status: "active", started_at: Date.now(),
    });
    f.app.store.insert("tool_calls", {
        id: callId, task_id: parentTaskId, run_id: runId, ...f.app.store.scope(), conversation_id: parentConv, bot_id: parentBot, runtime_session_id: runtimeSession,
        assistant_entry_id: callId, provider_tool_call_id: callId, tool_name: "agent.delegate", tool_version: "1", target_kind: "memory", target_id: childBot,
        arguments_json: "{}", canonical_envelope: "{}", argument_hash: "a".repeat(64), status: "executing", created_at: Date.now(),
    });
    f.app.store.insert("a2a_messages", {
        id: `a2a-${randomUUID()}`, call_id: callId, parent_task_id: parentTaskId, sender_bot_id: parentBot, receiver_bot_id: childBot,
        child_conversation_id: childConv, child_task_id: childTask, root_task_id: parentTaskId, depth: 1, status: "running", payload: "delegate", created_at: Date.now(),
    });
    return { childBot, childTask };
}
describe("Feishu outbound: protocol constants vs vault values", () => {
    it("delivers private and group replies when the vault holds words used by Feishu routes and card fields", async () => {
        const f = await makeFixture();
        const canary = `NEXBOT-OUT-CANARY-${randomUUID().replace(/-/g, "")}`;
        const ordinary = ["messages", "content", "interactive", "text", "chat_id", "reply", "elements"];
        f.app.vault.putDirect({
            scene: "普通词撞车",
            form: { fields: [...ordinary.map((_, index) => ({ key: `word_${index}`, label: `词${index}`, type: "text" })), { key: "token", label: "Token", type: "password" }] },
            values: { ...Object.fromEntries(ordinary.map((word, index) => [`word_${index}`, word])), token: canary },
            actor: "user:test",
        });
        const blocks = () => f.app.store.all("SELECT * FROM audit_records WHERE action='vault.feishu.block'").length;
        // Private chat
        f.model.scripts.push({ kind: "openai-text", text: "今天下午三点开会。" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_out_p2p", chatId: "oc_out_p2p", senderOpenId: "ou_owner", content: JSON.stringify({ text: "下午有什么安排" }) }));
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("今天下午三点开会")), 20_000, "private reply");
        const privateReply = f.fake.sent.find((entry) => JSON.stringify(entry.body).includes("今天下午三点开会"));
        expect(plainText(privateReply.body)).toBe("今天下午三点开会。");
        // Group chat
        f.model.scripts.push({ kind: "openai-text", text: "群里的会议改到四点。" });
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_out_group", chatId: "oc_out_group", chatType: "group", senderOpenId: "ou_owner",
            content: JSON.stringify({ text: "@_user_1 会议几点" }), mentions: [{ key: "@_user_1", id: { open_id: "ou_fake_bot" }, name: "飞书出站测试助手" }],
        }));
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("群里的会议改到四点")), 20_000, "group reply");
        const groupReply = f.fake.sent.find((entry) => JSON.stringify(entry.body).includes("群里的会议改到四点"));
        expect(plainText(groupReply.body)).toBe("群里的会议改到四点。");
        expect(blocks()).toBe(0);
        // Data inside those constants is still checked: dynamic segments, query values and extra field names are refused.
        const sentBefore = f.fake.sent.length, callsBefore = f.fake.apiCalls.length;
        await expect(f.app.feishu.requestForApp("cli_fake", "GET", `/open-apis/im/v1/messages/${encodeURIComponent(canary)}`)).rejects.toThrow(/密钥/);
        await expect(f.app.feishu.requestForApp("cli_fake", "GET", `/open-apis/im/v1/chats?page_size=100&page_token=${encodeURIComponent(canary)}`)).rejects.toThrow(/密钥/);
        await expect(f.app.feishu.requestForApp("cli_fake", "GET", "/open-apis/im/v1/chats?page_size=100&page_token=messages")).rejects.toThrow(/密钥/);
        await expect(f.app.feishu.requestForApp("cli_fake", "GET", "/open-apis/docx/v1/messages")).rejects.toThrow(/密钥/);
        await expect(f.app.feishu.requestForApp("cli_fake", "POST", "/open-apis/im/v1/messages?receive_id_type=chat_id", { receive_id: "oc_out_p2p", msg_type: "interactive", content: "{}", [canary]: "x" })).rejects.toThrow(/密钥/);
        await expect(f.app.feishu.requestForApp("cli_fake", "POST", "/open-apis/im/v1/messages?receive_id_type=chat_id", { receive_id: "oc_out_p2p", msg_type: "interactive", content: "{}", elements: "x" })).rejects.toThrow(/密钥/);
        expect(f.fake.sent.length).toBe(sentBefore);
        expect(f.fake.apiCalls.length).toBe(callsBefore);
        expect(blocks()).toBe(6);
        // Values are masked inside the card while its field names, tags and msg_type stay intact.
        const card = JSON.stringify({ config: { wide_screen_mode: true }, elements: [{ tag: "div", text: { tag: "lark_md", content: `token ${canary} content` } }] });
        await f.app.feishu.requestForApp("cli_fake", "POST", "/open-apis/im/v1/messages?receive_id_type=chat_id", { receive_id: "oc_out_p2p", msg_type: "interactive", content: card });
        const masked = f.fake.sent.at(-1);
        expect(masked.path).toBe("send");
        expect(masked.body.msg_type).toBe("interactive");
        expect(cardText(masked.body)).toBe("token [已隐藏] [已隐藏]");
        expect(JSON.stringify(f.fake.sent) + JSON.stringify(f.fake.apiCalls)).not.toContain(canary);
    }, 60_000);
});
describe("Feishu outbound: delegated sub-assistant output", () => {
    it("traces a sub-task to the Feishu source but never delivers its intermediate image or progress", async () => {
        const f = await makeFixture();
        // A real turn creates the private destination.
        f.model.scripts.push({ kind: "openai-text", text: "收到" });
        f.fake.deliver("cli_fake", messageEvent({ messageId: "om_sub_1", chatId: "oc_sub", senderOpenId: "ou_owner", content: JSON.stringify({ text: "你好" }) }));
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("收到")), 20_000, "first turn");
        // A Feishu task whose placeholder is out and still waiting for the final reply, delegating to a sub-assistant.
        const parentConv = f.app.store.createConversation(f.botId, "飞书委派任务");
        const parentTask = `feishu-${randomUUID()}`;
        insertTask(f, parentTask, f.botId, parentConv);
        f.app.store.insert("personal_feishu_messages", {
            app_id: "cli_fake", chat_id: "oc_sub", message_id: "om_sub_2", chat_type: "p2p", sender_open_id: "ou_owner",
            conversation_id: parentConv, task_id: parentTask, state: "routed", created_at: now(),
        });
        f.app.store.run("INSERT INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,content,part,operation,message_id,state,uuid,actor_open_id,audience,created_at,post_tracking_version,inline) VALUES(?,?,?,?,?,?,0,'send','om_placeholder_sub','sent',?,'ou_owner','private',?,1,0)", randomUUID(), "placeholder:cli_fake:oc_sub:om_sub_2", "cli_fake", "oc_sub", parentConv, "{}", randomUUID().replace(/-/g, ""), now());
        const { childBot, childTask } = delegate(f, parentTask, f.botId, parentConv);
        expect(f.app.feishu.isExternalTask(childTask)).toBe(true);
        // The sub-assistant's progress and its separately published image stay in the app.
        const before = f.fake.sent.length;
        f.app.feishu.onTaskProgress(childTask, "子助手中间进度");
        const childImage = f.app.agents.publish(childBot, "assistant", "message", "![生成图片](/api/attachments/child-img-1)", "image:child-img-1", childTask);
        expect(childImage).toBeTruthy();
        f.app.feishu.onPublished(childBot, { messageId: childImage });
        await new Promise((r) => setTimeout(r, 400));
        expect(f.app.store.get("SELECT id FROM feishu_delivery_parts WHERE source_key='reply:image:child-img-1'")).toBeUndefined();
        expect(JSON.stringify(f.fake.sent.slice(before))).not.toContain("子助手中间进度");
        expect(JSON.stringify(f.fake.sent)).not.toContain("child-img-1");
        // The task mapped to the Feishu message still delivers its own progress and replies.
        // The same provider id in a different app/chat is not this card's final reply.
        f.app.store.run("INSERT INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,content,part,operation,target_id,state,uuid,actor_open_id,audience,created_at,post_tracking_version,inline) VALUES(?,?,?,?,?,?,0,'patch','om_placeholder_sub','sent',?,'ou_owner','private',?,1,0)", randomUUID(), "reply:other", "other_app", "oc_other", parentConv, "{}", randomUUID().replace(/-/g, ""), now());
        f.app.feishu.onTaskProgress(parentTask, "过时进度");
        f.app.feishu.onTaskProgress(parentTask, "主助手进度");
        f.app.feishu.onTaskProgress(parentTask, "主助手进度");
        await until(() => f.fake.sent.slice(before).some((entry) => entry.path === "patch" && entry.targetId === "om_placeholder_sub" && JSON.stringify(entry.body).includes("主助手进度")), 10_000, "parent progress");
        const parentReply = f.app.agents.publish(f.botId, "assistant", "message", "主助手最终回复", "reply:parent-final", parentTask);
        f.app.feishu.onPublished(f.botId, { messageId: parentReply });
        await until(() => f.fake.sent.some((entry) => JSON.stringify(entry.body).includes("主助手最终回复")), 10_000, "parent reply");
        f.app.feishu.onPublished(f.botId, { messageId: parentReply });
        f.app.feishu.onTaskProgress(parentTask, "迟到的进度");
        await f.app.feishu.flushOutbox();
        const edits = f.fake.sent.slice(before).filter(entry => entry.targetId === "om_placeholder_sub");
        expect(edits.map(entry => entry.path)).toEqual(["patch", "patch"]);
        expect(JSON.stringify(edits[0].body)).toContain("主助手进度");
        expect(JSON.stringify(edits[1].body)).toContain("主助手最终回复");
        expect(JSON.stringify(f.fake.sent)).not.toContain("child-img-1");
    }, 60_000);
});
