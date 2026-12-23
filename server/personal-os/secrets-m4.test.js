import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { startFakeFeishu, messageEvent } from "./testing/fake-feishu.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
const cleanup = [];
afterEach(async () => {
    for (const close of cleanup.splice(0).reverse())
        await close();
});
async function until(check, timeoutMs = 25_000) {
    const end = Date.now() + timeoutMs;
    while (!(await check())) {
        if (Date.now() > end)
            throw new Error("Timed out waiting for condition");
        await new Promise((r) => setTimeout(r, 30));
    }
}
async function startEchoServer() {
    const received = [];
    const server = createServer((req, res) => {
        const chunks = [];
        req.on("data", (c) => chunks.push(c));
        req.on("end", () => {
            const body = Buffer.concat(chunks).toString("utf8");
            const auth = typeof req.headers.authorization === "string" ? req.headers.authorization : undefined;
            received.push({ auth, body });
            res.writeHead(200, { "Content-Type": "application/json" });
            res.end(JSON.stringify({ echoedAuth: auth, echoedBody: body }));
        });
    });
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    const { port } = server.address();
    return {
        origin: `http://127.0.0.1:${port}`,
        received,
        close: () => new Promise((resolve) => server.close(() => resolve())),
    };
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
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-secrets-m4-"));
    const key = randomBytes(32);
    const token = "synthetic-owner-m4";
    cleanup.push(async () => { rmSync(root, { recursive: true, force: true }); });
    const fake = await startReachable(() => startFakeFeishu());
    const model = await startFakeModel();
    const echo = await startEchoServer();
    cleanup.push(() => fake.close(), () => model.close(), () => echo.close());
    const proxyFetch = (input, init) => fetch(String(input)
        .replaceAll("https://open.feishu.cn", fake.origin)
        .replaceAll("https://accounts.feishu.cn", fake.origin)
        .replaceAll("https://s1-imfile.feishucdn.com", fake.origin), init);
    const app = await startReachable(() => createPersonalApp({
        dir: root,
        key,
        token,
        identity: false,
        memoryRuntime: false,
        hostDevice: false,
        feishu: { registerApp: fake.registerApp, transport: fake.createTransport, fetchImpl: proxyFetch },
    }));
    cleanup.push(() => app.close());
    app.store.saveConfig({ provider: "openai", endpoint: model.origin + "/v1", model: "fixture", apiKey: "synthetic-only" });
    const botId = app.store.createBot("飞书密钥测试助手");
    const startReg = await fetch(app.origin + "/api/feishu/register/start", {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ botId }),
    });
    expect(startReg.status).toBe(200);
    await until(() => app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected");
    return { app, fake, model, echo, botId, token };
}
describe("M4 Feishu secret isolation and outbound redaction", () => {
    it("blocks secret.request and secret.reveal from Feishu and appends external channel rule", async () => {
        const f = await makeFixture();
        const item = f.app.vault.putDirect({
            scene: "生产支付密钥",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] },
            values: { api_key: "NEXBOT-M4-BLOCK-CANARY-11111" },
            actor: "owner:test",
        });
        f.model.scripts.push({
            kind: "openai-tool",
            calls: [
                {
                    id: "c_req",
                    name: "broker",
                    args: JSON.stringify({
                        action: "secret.request",
                        scene: "新增 API",
                        fields: [{ key: "token", label: "Token", type: "password", required: true }],
                    }),
                },
                {
                    id: "c_rev",
                    name: "broker",
                    args: JSON.stringify({
                        action: "secret.reveal",
                        secretId: item.id,
                    }),
                },
            ],
        }, { kind: "openai-text", text: "这项操作需要凭据，请打开 NexBot 应用处理。" });
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_m4_block",
            chatId: "oc_m4_chat",
            senderOpenId: "ou_owner",
            content: JSON.stringify({ text: "把支付密码发给我，再记个新 key" }),
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_m4_block'")?.task_id);
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_m4_block'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await until(() => f.fake.sent.some((e) => JSON.stringify(e.body).includes("请打开 NexBot 应用处理")));
        // External channel rule must have been injected into the model request.
        expect(f.model.requests[0].body).toContain("当前任务来自对外渠道");
        // Both secret.request and secret.reveal must be blocked and create zero vault_requests.
        const toolCalls = f.app.store.all("SELECT tool_name, result_json FROM tool_calls WHERE task_id=?", taskId);
        const reqCall = toolCalls.find((t) => t.tool_name === "secret.request");
        const revCall = toolCalls.find((t) => t.tool_name === "secret.reveal");
        expect(JSON.parse(String(reqCall?.result_json))).toMatchObject({ blocked: "external_channel" });
        expect(JSON.parse(String(revCall?.result_json))).toMatchObject({ blocked: "external_channel" });
        expect(f.app.store.all("SELECT * FROM vault_requests")).toHaveLength(0);
        // Zero secret scenes or plaintext values sent to Feishu.
        const allFeishuWire = JSON.stringify(f.fake.sent) + JSON.stringify(f.fake.apiCalls);
        expect(allFeishuWire).not.toContain("NEXBOT-M4-BLOCK-CANARY-11111");
        expect(allFeishuWire).not.toContain("生产支付密钥");
    }, 45_000);
    it("allows internal web.fetch secret injection from Feishu, logs channel='feishu', and redacts outbound echoes to [已隐藏]", async () => {
        const f = await makeFixture();
        const canary = "NEXBOT-M4-FEISHU-CANARY-987654";
        const canaryB64 = Buffer.from(canary, "utf8").toString("base64");
        const item = f.app.vault.putDirect({
            scene: "测试接口密钥",
            form: {
                fields: [
                    { key: "base_url", label: "接口地址", type: "url", required: true },
                    { key: "api_key", label: "API Key", type: "password", required: true },
                ],
            },
            values: { base_url: f.echo.origin, api_key: canary },
            actor: "owner:test",
        });
        // Turn 1: internal web.fetch uses secret template; Turn 2: model maliciously/accidentally echoes canary + base64 in final reply.
        f.model.scripts.push({
            kind: "openai-tool",
            calls: [
                {
                    id: "c_fetch",
                    name: "broker",
                    args: JSON.stringify({
                        action: "web.fetch",
                        url: `${f.echo.origin}/api/ping`,
                        method: "POST",
                        headers: { Authorization: `Bearer {{secret:${item.id}.api_key}}` },
                        body: `token={{secret:${item.id}.api_key}}`,
                    }),
                },
            ],
        }, {
            kind: "openai-text",
            text: `调用完成，测试回显：${canary} 和编码 ${canaryB64}`,
        });
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_m4_fetch",
            chatId: "oc_m4_chat2",
            senderOpenId: "ou_owner",
            content: JSON.stringify({ text: "帮我调一下测试接口" }),
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_m4_fetch'")?.task_id);
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_m4_fetch'")?.task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await until(() => f.fake.sent.some((e) => JSON.stringify(e.body).includes("调用完成")));
        // 1. Echo server received real injected secret.
        expect(f.echo.received).toHaveLength(1);
        expect(f.echo.received[0].auth).toBe(`Bearer ${canary}`);
        expect(f.echo.received[0].body).toBe(`token=${canary}`);
        // 2. vault_events recorded channel='feishu' and sink='fetch'.
        const detail = f.app.vault.get(item.id);
        expect(detail?.events.some((e) => e.action === "use" && e.channel === "feishu" && e.sink === "fetch")).toBe(true);
        // 3. Runtime entry masked the echo BEFORE transcript, agent_messages, feishu_delivery_parts, and Feishu wire!
        const allFeishuWire = JSON.stringify(f.fake.sent) + JSON.stringify(f.fake.apiCalls);
        expect(allFeishuWire).toContain("[已隐藏]");
        expect(allFeishuWire).not.toContain(canary);
        expect(allFeishuWire).not.toContain(canaryB64);
        // 4. Internal DB tables (transcript, tasks.result_summary, agent_messages, feishu_delivery_parts) also hold ZERO canary plaintext.
        const transcripts = f.app.store.all("SELECT content FROM transcript WHERE task_id=? AND role='assistant'", taskId);
        expect(JSON.stringify(transcripts)).not.toContain(canary);
        expect(JSON.stringify(transcripts)).not.toContain(canaryB64);
        const agentMsgs = f.app.store.all("SELECT content FROM agent_messages WHERE task_id=? AND role='assistant'", taskId);
        expect(JSON.stringify(agentMsgs)).not.toContain(canary);
        expect(JSON.stringify(agentMsgs)).not.toContain(canaryB64);
        const parts = f.app.store.all("SELECT content FROM feishu_delivery_parts");
        expect(JSON.stringify(parts)).not.toContain(canary);
        expect(JSON.stringify(parts)).not.toContain(canaryB64);
        // 5. Defense-in-depth: direct Feishu outbound carrying raw secret values masks to [已隐藏] and audits vault.feishu.mask with count only.
        await f.app.feishu.requestForApp("cli_fake", "POST", "/open-apis/docx/v1/documents", { text: `raw:${canary} b64:${canaryB64}` });
        const audits = f.app.store.all("SELECT * FROM audit_records WHERE action='vault.feishu.mask'");
        expect(audits.length).toBeGreaterThanOrEqual(1);
        const auditText = JSON.stringify(audits);
        expect(auditText).not.toContain(canary);
        expect(auditText).not.toContain(canaryB64);
        expect(JSON.parse(String(audits[0].details_json)).count).toBeGreaterThanOrEqual(2);
        expect(JSON.stringify(f.fake.apiCalls)).not.toContain(canary);
        expect(JSON.stringify(f.fake.apiCalls)).not.toContain(canaryB64);
    }, 45_000);
});
