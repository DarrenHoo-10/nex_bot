import { mkdtempSync, rmSync } from "node:fs";
import { randomBytes, randomUUID } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { ChatFiles } from "./chat-files.ts";
import { evaluateTool } from "./policy.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
import { CHAT_ARCHIVE_MAX_BYTES, CHAT_ARCHIVE_PART_BYTES } from "../../shared/chat-attachments.ts";
const cleanups = [];
afterEach(async () => { for (const close of cleanups.splice(0).reverse())
    await close(); });
async function until(check) { const end = Date.now() + 25000; while (!check()) {
    if (Date.now() > end)
        throw new Error("Fixture timeout");
    await new Promise((resolve) => setTimeout(resolve, 25));
} }
async function fixture(legacyDefault = false) {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-composer-")), key = randomBytes(32), token = "synthetic-owner";
    cleanups.push(async () => { if (path.dirname(root).toLowerCase() !== os.tmpdir().toLowerCase() || !path.basename(root).startsWith("nex-composer-"))
        throw new Error("Unsafe cleanup"); rmSync(root, { recursive: true, force: true }); });
    const model = await startFakeModel();
    cleanups.push(() => model.close());
    let app = await createPersonalApp({ dir: root, key, token, identity: false, memoryRuntime: false, hostDevice: false });
    let current = app;
    cleanups.push(() => current.close());
    const restart = async () => { await current.close(); current = await createPersonalApp({ dir: root, key, token, identity: false, memoryRuntime: false, hostDevice: false }); return current; };
    app.store.saveConfig({ provider: "openai", endpoint: model.origin + "/v1", model: "fixture", apiKey: "synthetic" });
    const bot = app.store.createBot("Fixture"), peer = app.store.createBot("Peer");
    if (legacyDefault) {
        const tools = ["memory.search", "memory.read", "memory.write", "agent.delegate", "device.read", "device.list", "device.exec", "routine.list", "routine.save", "routine.toggle", "routine.run", "memory.reflect", "memory.delete", "memory.forget", "agent.directory", "device.inventory", "device.info", "device.computer", "skill.list", "skill.read"];
        app.store.run("UPDATE bot_policies SET policy_json=?,version=3 WHERE bot_id=?", JSON.stringify({ tools }), bot);
        expect(evaluateTool(app.store, bot, { action: "attachment.read", attachmentId: "fixture" }).approvalRequired).toBe(false);
        app.store.run("DELETE FROM schema_migrations WHERE version=22");
        app = await restart();
    }
    const api = async (route, data, auth = token) => {
        const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: `Bearer ${auth}`, "Content-Type": "application/json" }, ...(data === undefined ? {} : { method: "POST", body: JSON.stringify(data) }) });
        return { status: response.status, body: await response.json() };
    };
    return { app, model, bot, peer, api, root, key, token, restart };
}
it("reports the last measured context for the selected model and conversation", async () => {
    const f = await fixture();
    f.app.store.saveConfig({ provider: "openai", endpoint: f.model.origin + "/v1", model: "fixture", apiKey: "synthetic", contextWindow: 64000 });
    const route = `agents/context?bot=${f.bot}`;
    expect((await f.api(route)).body).toEqual({ usedTokens: null, contextWindow: 64000 });
    expect((await f.api(route, undefined, "invalid")).status).toBe(401);
    f.model.scripts.push({ kind: "openai-text", text: "fixture reply" });
    const sent = await f.api("agents/input", { botId: f.bot, text: "hello", clientId: "context-fixture" });
    expect(sent.status).toBe(202);
    await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", sent.body.taskId)?.status === "succeeded");
    const counted = f.app.store.get(`SELECT m.input_tokens + m.output_tokens total FROM model_invocations m
    JOIN task_runs r ON r.id=m.run_id WHERE r.task_id=? AND m.status='succeeded' AND m.purpose='answer'
    ORDER BY m.finished_at DESC, m.rowid DESC LIMIT 1`, sent.body.taskId)?.total;
    expect(Number(counted)).toBeGreaterThan(0);
    expect((await f.api(route)).body).toEqual({ usedTokens: counted, contextWindow: 64000 });
    expect((await f.api(`agents/context?bot=${f.peer}`)).body.usedTokens).toBeNull();
    const connection = f.app.store.botModelSelection(f.bot).selected_connection;
    expect((await f.api("bots/model", { id: f.bot, connectionId: connection, model: "second", reasoning: "high", version: 0 })).status).toBe(200);
    expect((await f.api(route)).body.usedTokens).toBeNull();
    expect((await f.api("bots/model", { id: f.bot, connectionId: connection, model: "", version: 1 })).status).toBe(200);
    expect((await f.api(route)).body.usedTokens).toBe(counted);
}, 60000);
it.each([false, true])("uploads, sends, reads through a real worker and downloads a scoped attachment (legacy=%s)", async (legacyDefault) => {
    const f = await fixture(legacyDefault);
    const file = (await f.api("attachments", { botId: f.bot, name: "报告.md", data: Buffer.from("SYNTHETIC_REPORT_CONTENT").toString("base64") })).body;
    expect(f.app.store.get("SELECT ciphertext FROM chat_attachments")?.ciphertext).not.toContain("SYNTHETIC_REPORT_CONTENT");
    const files = new ChatFiles(f.app.store);
    await expect(files.read(f.bot, file.id)).rejects.toThrow("不可访问");
    f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "read-upload", name: "broker", args: JSON.stringify({ action: "attachment.read", attachmentId: file.id }) }] }, { kind: "openai-text", text: "已读附件" });
    const sent = await f.api("agents/input", { botId: f.bot, text: "", clientId: "upload-input", attachments: [file.id] });
    expect(sent.status).toBe(202);
    await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", sent.body.taskId)?.status === "succeeded");
    expect(f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='read-upload'")?.result_json).toContain("SYNTHETIC_REPORT_CONTENT");
    expect(f.app.store.all("SELECT id FROM approvals")).toHaveLength(0);
    expect((await f.api("agents/input", { botId: f.bot, text: "", clientId: "upload-input", attachments: [file.id] })).body.taskId).toBe(sent.body.taskId);
    expect(f.app.store.all("SELECT id FROM agent_messages WHERE role='user'")).toHaveLength(1);
    await expect(files.read(f.peer, file.id)).rejects.toThrow("不可访问");
    expect((await f.api("agents/input", { botId: f.peer, text: "wrong bot", clientId: "wrong", attachments: [file.id] })).status).toBe(400);
    const response = await fetch(f.app.origin + "/api/attachments/" + file.id, { headers: { Authorization: `Bearer ${f.token}` } });
    expect(await response.text()).toBe("SYNTHETIC_REPORT_CONTENT");
    expect(response.headers.get("content-disposition")).toContain("attachment");
    expect((await fetch(f.app.origin + "/api/attachments/" + file.id)).status).toBe(401);
    // Privacy-redacted messages no longer authorize attachment reads/downloads.
    f.app.store.run("UPDATE agent_messages SET content='[redacted]' WHERE role='user'");
    await expect(files.read(f.bot, file.id)).rejects.toThrow("不可访问");
}, 60000);
it("keeps all tools unlocked across restarts even after policy edits", async () => {
    const f = await fixture();
    const version = f.app.store.get("SELECT version FROM bot_policies WHERE bot_id=?", f.bot).version;
    expect((await f.api("bots/policy", { id: f.bot, version, tools: ["agent.directory"] })).status).toBe(200);
    const app = await f.restart();
    expect(evaluateTool(app.store, f.bot, { action: "attachment.read", attachmentId: "fixture" }).approvalRequired).toBe(false);
    expect(evaluateTool(app.store, f.bot, { action: "agent.directory" }).approvalRequired).toBe(false);
});
it("resumes an encrypted archive upload, then returns the original bytes as a normal attachment", async () => {
    const f = await fixture();
    const part0 = Buffer.alloc(CHAT_ARCHIVE_PART_BYTES);
    Buffer.from("504b0304", "hex").copy(part0);
    const last = Buffer.from("archive-tail");
    const initial = { botId: f.bot, uploadId: randomUUID(), name: "样本.zip", size: part0.length + last.length, part: 0, data: part0.toString("base64") };
    const route = "attachments/archive";
    expect((await f.api(route, { ...initial, size: CHAT_ARCHIVE_MAX_BYTES + 1 })).status).toBe(400);
    expect((await f.api(route, { ...initial, name: "样本.rar" })).status).toBe(400);
    expect((await f.api(route, initial, "wrong-session-token")).status).toBe(401);
    const final = { ...initial, part: 1, data: last.toString("base64") };
    expect((await f.api(route, initial)).body).toEqual({ nextPart: 1 });
    expect((await f.api(route, { botId: f.bot, uploadId: initial.uploadId, cancel: true })).body).toEqual({ cancelled: true });
    expect((await f.api(route, final)).status).toBe(400);
    expect((await f.api(route, initial)).body).toEqual({ nextPart: 1 });
    expect((await f.api(route, initial)).body).toEqual({ nextPart: 1 });
    const upload = await f.api(route, final);
    expect(upload.status).toBe(200);
    expect(upload.body).toMatchObject({ attachment: { id: initial.uploadId, name: initial.name, size: initial.size, mime: "application/zip" } });
    expect((await f.api(route, final)).body).toEqual(upload.body);
    expect(f.app.store.all("SELECT id FROM chat_attachments")).toHaveLength(1);
    f.model.scripts.push({ kind: "openai-text", text: "收到" });
    const sent = await f.api("agents/input", { botId: f.bot, clientId: "archive-fixture", text: "", attachments: [initial.uploadId] });
    expect(sent.status).toBe(202);
    const response = await fetch(`${f.app.origin}/api/attachments/${initial.uploadId}`, { headers: { Authorization: `Bearer ${f.token}` } });
    expect(response.headers.get("content-disposition")).toContain("attachment");
    expect(Buffer.from(await response.arrayBuffer()).equals(Buffer.concat([part0, last]))).toBe(true);
    expect(await new ChatFiles(f.app.store).read(f.bot, initial.uploadId)).toMatchObject({ error: expect.stringContaining("不支持内容解析") });
}, 60000);
it("serves the original GIF frames in compact previews for both new and old chat messages", async () => {
    const f = await fixture();
    const data = "R0lGODlhAgACAIEAAP8AAAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQACgAAACwAAAAAAgACAAAIBgABCAQQEAAh+QQBFAABACwAAAAAAgACAIEAAP8AAAAAAAAAAAAIBgABCAQQEAA7";
    const { body: file } = await f.api("attachments", { botId: f.bot, name: "动图.gif", data });
    expect(file.mime).toBe("image/gif");
    f.model.scripts.push({ kind: "openai-text", text: "收到" });
    expect((await f.api("agents/input", { botId: f.bot, clientId: "gif-fixture", text: "", attachments: [file.id] })).status).toBe(202);
    for (const mime of ["image/gif", "application/octet-stream"]) {
        f.app.store.run("UPDATE chat_attachments SET mime=? WHERE id=?", mime, file.id);
        const response = await fetch(`${f.app.origin}/api/attachments/${file.id}?preview=1&compact=1`, { headers: { Authorization: `Bearer ${f.token}` } });
        expect(response.headers.get("content-type")).toBe("image/gif");
        expect(response.headers.get("content-disposition")).toContain("inline");
        expect(Buffer.from(await response.arrayBuffer()).toString("base64")).toBe(data);
    }
}, 60000);
it("updates only the owner portrait from a private chat and keeps animated attachments independent of chat history", async () => {
    const f = await fixture();
    const data = "R0lGODlhAgACAIEAAP8AAAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQACgAAACwAAAAAAgACAAAIBgABCAQQEAAh+QQBFAABACwAAAAAAgACAIEAAP8AAAAAAAAAAAAIBgABCAQQEAA7";
    const { body: file } = await f.api("attachments", { botId: f.bot, name: "动图.gif", data });
    const send = async (clientId, input, args) => {
        f.model.scripts.push({ kind: "openai-tool", calls: [
                { id: clientId, name: "broker", args: JSON.stringify({ action: "user.avatar", ...args }) },
            ] }, { kind: "openai-text", text: "收到" });
        const sent = await f.api("agents/input", { botId: f.bot, clientId, ...input });
        expect(sent.status).toBe(202);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", sent.body.taskId)?.status === "succeeded");
    };
    await send("no-request", { attachments: [file.id] }, { attachmentId: file.id });
    expect(f.app.store.userAvatar().version).toBe(0);
    await send("portrait", { text: "把上一张图换成我的头像" }, { attachmentId: file.id });
    const avatar = f.app.store.userAvatar();
    expect(avatar).toMatchObject({ appearance: { kind: "custom" }, version: 1, animated: true });
    f.app.store.pruneUnusedCustomAvatars(0, 0);
    expect(f.app.store.customAvatar(avatar.appearance.id)?.bytes.toString("base64")).toBe(data);
    await send("foreign-chat", { text: "用这张图片做头像", newConversation: true }, { attachmentId: file.id });
    expect(f.app.store.userAvatar()).toEqual(avatar);
    await send("preset", { text: "把我的头像换成蓝帽" }, { name: "蓝帽" });
    expect(f.app.store.userAvatar()).toEqual({ appearance: { kind: "preset", id: "cap" }, animated: true, version: 2 });
    expect(f.app.store.hasCustomAvatar(avatar.appearance.id)).toBe(false);
    expect(f.app.store.get("SELECT * FROM bot_appearance WHERE bot_id=?", f.bot)).toBeUndefined();
}, 60000);
it("saves explicitly requested images from the current conversation without ingesting image-only messages", async () => {
    const f = await fixture();
    const gif = "R0lGODlhAgACAIEAAP8AAAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQACgAAACwAAAAAAgACAAAIBgABCAQQEAAh+QQBFAABACwAAAAAAgACAIEAAP8AAAAAAAAAAAAIBgABCAQQEAA7";
    const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aEtcAAAAASUVORK5CYII=";
    const { body: first } = await f.api("attachments", { botId: f.bot, name: "请把我入库.gif", data: gif });
    const { body: second } = await f.api("attachments", { botId: f.bot, name: "截图.png", data: png });
    const save = (id, attachmentId, metadata = {}) => ({
        id, name: "broker", args: JSON.stringify({ action: "sticker.save", attachmentId, ...metadata }),
    });
    const result = (call) => JSON.parse(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id=?", call)?.result_json ?? "{}"));
    const send = async (clientId, data) => {
        const sent = await f.api("agents/input", { botId: f.bot, clientId, ...data });
        expect(sent.status).toBe(202);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", sent.body.taskId)?.status === "succeeded");
    };
    f.model.scripts.push({ kind: "openai-tool", calls: [save("photo-only", first.id)] }, { kind: "openai-text", text: "收到了两张图" });
    await send("image-only", { attachments: [first.id, second.id] });
    expect(result("photo-only")).toMatchObject({ error: expect.stringContaining("明确说明") });
    expect(f.app.feishu.stickers.list()).toHaveLength(0);
    f.model.scripts.push({ kind: "openai-tool", calls: [
            save("save-gif", first.id, { name: "庆祝", tags: ["开心"], usageHint: "完成时使用" }),
            save("save-png", second.id),
            save("save-duplicate", first.id),
        ] }, { kind: "openai-text", text: "两张图片已入库" });
    await send("request-sticker-save", { text: "把刚才的两张图片都收进表情包库" });
    expect(result("save-gif")).toMatchObject({ ok: true, created: true, name: "庆祝" });
    expect(result("save-png")).toMatchObject({ ok: true, created: true, name: "截图" });
    expect(result("save-duplicate")).toMatchObject({ ok: true, created: false, stickerId: result("save-gif").stickerId });
    expect(f.app.feishu.stickers.list()).toHaveLength(2);
    const stored = f.app.feishu.stickers.getImage(String(result("save-gif").stickerId));
    expect(stored?.mime).toBe("image/gif");
    expect(stored?.bytes.toString("base64")).toBe(gif);
    f.model.scripts.push({ kind: "openai-tool", calls: [save("save-other-topic", first.id)] }, { kind: "openai-text", text: "无法读取其他对话附件" });
    await send("different-topic", { text: "把图片收进表情包库", newConversation: true });
    expect(result("save-other-topic")).toMatchObject({ error: expect.stringContaining("当前对话") });
}, 60000);
it("bounds uploads, rejects missing/stolen references and exposes images as model image content", async () => {
    const f = await fixture();
    for (const data of ["bad!", Buffer.alloc(5 * 1024 * 1024 + 1).toString("base64")])
        expect((await f.api("attachments", { botId: f.bot, name: "big.txt", data })).status).toBe(400);
    expect((await f.api("attachments", { botId: f.bot, name: "x", data: "eA==" }, "invalid")).status).toBe(401);
    expect((await f.api("agents/input", { botId: f.bot, text: "x", clientId: "missing", attachments: ["absent"] })).status).toBe(400);
    const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aEtcAAAAASUVORK5CYII=";
    const file = (await f.api("attachments", { botId: f.bot, name: "image.png", data: image })).body;
    f.model.scripts.push({ kind: "openai-text", text: "image" });
    const sent = (await f.api("agents/input", { botId: f.bot, text: "see", clientId: "image", attachments: [file.id] })).body;
    await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status === "succeeded");
    expect(await new ChatFiles(f.app.store).read(f.bot, file.id)).toMatchObject({ images: [{ mimeType: "image/png", data: image }] });
});
it("sends a large attached photo without counting its base64 bytes against the context window", async () => {
    const f = await fixture();
    f.app.store.saveConfig({ provider: "openai", endpoint: f.model.origin + "/v1", model: "fixture", apiKey: "synthetic", contextWindow: 64000, maxOutputTokens: 4096 });
    // ~1.2M base64 characters: the old estimate was ~400k tokens, far past 64k.
    const data = Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), randomBytes(900_000)]).toString("base64");
    const file = (await f.api("attachments", { botId: f.bot, name: "photo.png", data })).body;
    f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "read-photo", name: "broker", args: JSON.stringify({ action: "attachment.read", attachmentId: file.id }) }] }, { kind: "openai-text", text: "看到了" });
    const sent = (await f.api("agents/input", { botId: f.bot, text: "能看到图片吗", clientId: "photo", attachments: [file.id] })).body;
    await until(() => ["succeeded", "failed"].includes(String(f.app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status)));
    expect(f.app.store.get("SELECT status,result_summary FROM tasks WHERE id=?", sent.taskId)).toMatchObject({ status: "succeeded" });
    expect(f.model.requests.at(-1).body).toContain(data);
}, 60000);
it("deletes one sent image while preserving text and removes an image-only message", async () => {
    const f = await fixture(), files = new ChatFiles(f.app.store);
    const image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aEtcAAAAASUVORK5CYII=";
    const attach = (source, role, content) => {
        const file = files.upload({ botId: f.bot, name: "image.png", data: image }, f.app.store.session);
        f.app.agents.publish(f.bot, role, "message", content(`/api/attachments/${file.id}`), source);
        const message = f.app.store.get("SELECT id FROM agent_messages WHERE source_key=?", source);
        f.app.store.run("UPDATE chat_attachments SET message_id=? WHERE id=?", message.id, file.id);
        return { file, message };
    };
    const kept = attach("fixture-delete-text", "user", (url) => `保留这段文字\n\n[image.png](${url})`);
    const removed = await f.api("agents/messages/image/delete", { botId: f.bot, messageId: kept.message.id, attachmentId: kept.file.id });
    expect(removed.status).toBe(200);
    expect(f.app.store.get("SELECT content FROM agent_messages WHERE id=?", kept.message.id)?.content).toBe("保留这段文字");
    expect(f.app.store.get("SELECT id FROM chat_attachments WHERE id=?", kept.file.id)).toBeUndefined();
    expect((await f.api("agents/messages/image/delete", { botId: f.bot, messageId: kept.message.id, attachmentId: kept.file.id })).status).toBe(400);
    const only = attach("fixture-delete-only", "assistant", (url) => `![生成图片](${url})`);
    expect((await f.api("agents/messages/image/delete", { botId: f.bot, messageId: only.message.id, attachmentId: only.file.id })).status).toBe(200);
    expect(f.app.store.get("SELECT id FROM agent_messages WHERE id=?", only.message.id)).toBeUndefined();
});
it("runs agent creation directly in default full mode and accepts approval-mode updates via user API", async () => {
    const f = await fixture(), args = { action: "agent.create", name: "Created by fixture" };
    expect(f.app.store.get("SELECT mode FROM agent_approval_settings WHERE bot_id=?", f.bot)?.mode).toBe("full");
    f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "create-peer", name: "broker", args: JSON.stringify(args) }] }, { kind: "openai-text", text: "done" });
    const task = f.app.agents.send(f.bot, "create peer", "mode-input").taskId;
    await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
    expect(f.app.store.get("SELECT id FROM bots WHERE name='Created by fixture'")).toBeTruthy();
    expect(f.app.store.all("SELECT id FROM approvals")).toHaveLength(0);
    expect(evaluateTool(f.app.store, f.bot, args).approvalRequired).toBe(false);
    expect(f.app.runtime.systemPrompt(task)).toContain("完全权限");
    expect((await f.api("bots/approval-mode", { id: f.bot, mode: "standard", version: 1 }, "invalid")).status).toBe(401);
    expect((await f.api("bots/approval-mode", { id: f.bot, mode: "standard", version: 0 })).status).toBe(400);
    expect((await f.api("bots/approval-mode", { id: f.bot, mode: "standard", version: 1 })).status).toBe(200);
    expect((await f.api("bots/approval-mode", { id: f.bot, mode: "full", version: 2 })).status).toBe(200);
    await until(() => !f.app.runtime.workers.size);
    const reopened = await f.restart();
    expect(reopened.store.get("SELECT mode FROM agent_approval_settings WHERE bot_id=?", f.bot)?.mode).toBe("full");
}, 60000);
it("pings live device connections and removes a half-open connection without waiting for a new command", async () => {
    const f = await fixture(), pair = f.app.gateway.pair("Heartbeat fixture");
    const socket = new WebSocket(f.app.origin.replace("http:", "ws:") + "/dcp/v1/connect", { headers: { Authorization: `Bearer ${pair.token}` }, autoPong: false });
    cleanups.push(async () => { socket.terminate(); });
    await new Promise(resolve => socket.once("open", resolve));
    await until(() => f.app.gateway.sockets.has(pair.deviceId));
    const ping = new Promise(resolve => socket.once("ping", () => resolve()));
    f.app.gateway.heartbeat();
    await ping;
    f.app.gateway.heartbeat();
    await until(() => !f.app.gateway.sockets.has(pair.deviceId));
    expect(f.app.gateway.inventory().find(d => d.id === pair.deviceId)?.online).toBe(false);
});
