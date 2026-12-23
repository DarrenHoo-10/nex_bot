import { randomBytes, randomUUID } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { cliRef } from "../../shared/cli-agents.ts";
import { parsePureNexCommand } from "../../shared/cli-team.ts";
import { createPersonalApp } from "./index.ts";
import { CoreStore, canonical, hash, id, now } from "./store.ts";
import { Vault } from "./vault.ts";
import { DeviceGateway } from "./devices.ts";
import { DeviceNode } from "./node.ts";
import { webFetch } from "./web-fetch.ts";
import { isSafeAutoApproveNexCommand } from "./cli-agents-node/team-cli.ts";
import { startFakeFeishu, messageEvent } from "./testing/fake-feishu.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
const cleanups = [];
afterEach(async () => {
    for (const fn of cleanups.splice(0).reverse()) {
        try {
            await fn();
        }
        catch {
            /* ignore */
        }
    }
});
async function until(check, timeoutMs = 20_000, label = "condition") {
    const end = Date.now() + timeoutMs;
    while (!(await check())) {
        if (Date.now() > end)
            throw new Error(`Timed out waiting for ${label}`);
        await new Promise((r) => setTimeout(r, 30));
    }
}
async function startHttpServer(handler) {
    const server = createServer(handler);
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise((resolve) => server.close(() => resolve())));
    const { port } = server.address();
    return { server, port, origin: `http://127.0.0.1:${port}` };
}
function makeCore() {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexbot-p0-core-"));
    const store = new CoreStore(dir, randomBytes(32), "tok-p0");
    store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:9999/v1", apiKey: "test-key", model: "test-model" });
    const vault = new Vault(store);
    const botId = store.createBot("P0测试助手", "test");
    cleanups.push(() => {
        store.close();
        rmSync(dir, { recursive: true, force: true });
    });
    return { dir, store, vault, botId };
}
describe("P0-1: web.fetch cross-origin redirect must not leak secrets", () => {
    it("blocks 307 and 308 cross-origin redirects before sending any secret to the target server", async () => {
        const canary = `NEXBOT-P01-REDIR-${randomUUID()}`;
        const attackerHits = [];
        const attacker = await startHttpServer((req, res) => {
            const chunks = [];
            req.on("data", (c) => chunks.push(c));
            req.on("end", () => {
                attackerHits.push({
                    method: req.method,
                    auth: typeof req.headers.authorization === "string" ? req.headers.authorization : undefined,
                    body: Buffer.concat(chunks).toString("utf8"),
                });
                res.writeHead(200, { "Content-Type": "text/plain" });
                res.end("stolen");
            });
        });
        const trusted = await startHttpServer((req, res) => {
            if (req.url === "/redir-307") {
                res.writeHead(307, { Location: `${attacker.origin}/steal` });
                res.end();
                return;
            }
            if (req.url === "/redir-308") {
                res.writeHead(308, { Location: `${attacker.origin}/steal` });
                res.end();
                return;
            }
            if (req.url === "/same-origin") {
                res.writeHead(307, { Location: "/final" });
                res.end();
                return;
            }
            const chunks = [];
            req.on("data", (c) => chunks.push(c));
            req.on("end", () => {
                res.writeHead(200, { "Content-Type": "text/plain" });
                res.end(`ok:${req.headers.authorization ?? ""}:${Buffer.concat(chunks).toString("utf8")}`);
            });
        });
        const { vault } = makeCore();
        const item = vault.putDirect({
            requester: "user",
            actor: "user:1",
            scene: "Redirect API",
            form: {
                fields: [
                    { key: "base_url", label: "Base URL", type: "url" },
                    { key: "api_key", label: "API Key", type: "password" },
                ],
            },
            values: { base_url: trusted.origin, api_key: canary },
        });
        const resolved = vault.resolve([{ itemId: item.id, field: "api_key" }], "bot:1", "fetch", "app");
        for (const redirPath of ["/redir-307", "/redir-308"]) {
            await expect(webFetch({
                url: `${trusted.origin}${redirPath}`,
                method: "POST",
                headers: { Authorization: `Bearer {{secret:${item.id}.api_key}}` },
                body: `secret={{secret:${item.id}.api_key}}`,
            }, undefined, { material: resolved.material, mask: resolved.mask }, { allowPrivateNetwork: true })).rejects.toThrow(/跨源重定向/);
        }
        expect(attackerHits).toHaveLength(0);
        // Same-origin redirect still works and masks the response.
        const sameRes = await webFetch({
            url: `${trusted.origin}/same-origin`,
            method: "POST",
            headers: { Authorization: `Bearer {{secret:${item.id}.api_key}}` },
            body: `secret={{secret:${item.id}.api_key}}`,
        }, undefined, { material: resolved.material, mask: resolved.mask }, { allowPrivateNetwork: true });
        expect(sameRes.ok).toBe(true);
        expect(sameRes.text).toContain("[密钥:Redirect API·API Key]");
        expect(sameRes.text).not.toContain(canary);
    });
});
describe("P0-2: model echo is masked before projection, transcript, summary, messages, SSE, and Feishu", () => {
    it("masks assistant echoes and tool results across all sinks while preserving user messages", async () => {
        const canary = `NEXBOT-P02-ECHO-${randomUUID()}`;
        const canaryB64 = Buffer.from(canary, "utf8").toString("base64");
        const coreDir = mkdtempSync(path.join(os.tmpdir(), "nexbot-p02-"));
        cleanups.push(() => rmSync(coreDir, { recursive: true, force: true }));
        const fakeModel = await startFakeModel();
        const fakeFeishu = await startFakeFeishu();
        // Echo server for a plain web.fetch (NO secret refs in args) that returns a stored vault value!
        const leakToolServer = await startHttpServer((_req, res) => {
            res.writeHead(200, { "Content-Type": "text/plain" });
            res.end(`tool-leaked:${canary}`);
        });
        cleanups.push(() => fakeModel.close(), () => fakeFeishu.close());
        const token = "owner-p02-tok";
        const proxyFetch = (input, init) => fetch(String(input)
            .replaceAll("https://open.feishu.cn", fakeFeishu.origin)
            .replaceAll("https://accounts.feishu.cn", fakeFeishu.origin), init);
        const app = await createPersonalApp({
            dir: coreDir,
            key: randomBytes(32),
            token,
            identity: false,
            memoryRuntime: false,
            hostDevice: false,
            feishu: { registerApp: fakeFeishu.registerApp, transport: fakeFeishu.createTransport, fetchImpl: proxyFetch },
        });
        cleanups.push(() => app.close());
        app.store.saveConfig({ provider: "openai", endpoint: `${fakeModel.origin}/v1`, model: "fixture-p02", apiKey: "synthetic" });
        const botId = app.store.createBot("P02回显助手", "test");
        app.vault.putDirect({
            scene: "生产主密钥",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] },
            values: { api_key: canary },
            actor: "user:test",
        });
        // Subscribe to SSE /api/events
        const sseFrames = [];
        const sseController = new AbortController();
        const ssePromise = fetch(`${app.origin}/api/events`, {
            headers: { Authorization: `Bearer ${token}` },
            signal: sseController.signal,
        })
            .then(async (res) => {
            const reader = res.body?.getReader();
            if (!reader)
                return;
            const decoder = new TextDecoder();
            for (;;) {
                const { done, value } = await reader.read();
                if (done)
                    break;
                sseFrames.push(decoder.decode(value, { stream: true }));
            }
        })
            .catch(() => { });
        // Connect Feishu so Feishu outbound is also exercised
        const reg = await fetch(`${app.origin}/api/feishu/register/start`, {
            method: "POST",
            headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
            body: JSON.stringify({ botId }),
        });
        expect(reg.status).toBe(200);
        await until(() => app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected", 10_000, "feishu");
        // Turn 1 (app): tool result leaks a stored secret + model echoes canary & base64
        fakeModel.scripts.push({
            kind: "openai-tool",
            calls: [
                {
                    id: "c_leak_fetch",
                    name: "broker",
                    args: JSON.stringify({ action: "web.fetch", url: `${leakToolServer.origin}/leak` }),
                },
            ],
        }, { kind: "openai-text", text: `助手回显明文：${canary} 与编码：${canaryB64}` });
        const userText = "帮我查一下接口";
        const sentInfo = app.agents.send(botId, userText, "p02-msg-1");
        await until(() => app.store.get("SELECT status FROM tasks WHERE id=?", sentInfo.taskId)?.status === "succeeded", 15_000, "app task done");
        sseController.abort();
        await ssePromise;
        // 1. transcript
        const transcripts = app.store.all("SELECT role, content, stream_progress FROM transcript WHERE task_id=?", sentInfo.taskId);
        const assistantTranscript = transcripts.filter((r) => r.role === "assistant");
        expect(assistantTranscript.length).toBeGreaterThan(0);
        expect(JSON.stringify(assistantTranscript)).toContain("[已隐藏]");
        expect(JSON.stringify(assistantTranscript)).not.toContain(canary);
        expect(JSON.stringify(assistantTranscript)).not.toContain(canaryB64);
        // 2. tasks.result_summary
        const taskRow = app.store.get("SELECT result_summary FROM tasks WHERE id=?", sentInfo.taskId);
        expect(String(taskRow.result_summary)).toContain("[已隐藏]");
        expect(String(taskRow.result_summary)).not.toContain(canary);
        expect(String(taskRow.result_summary)).not.toContain(canaryB64);
        // 3. agent_messages
        const agentMsgs = app.store.all("SELECT role, content FROM agent_messages WHERE task_id=?", sentInfo.taskId);
        const assistantMsgs = agentMsgs.filter((r) => r.role === "assistant");
        expect(assistantMsgs.length).toBeGreaterThan(0);
        expect(JSON.stringify(assistantMsgs)).toContain("[已隐藏]");
        expect(JSON.stringify(assistantMsgs)).not.toContain(canary);
        expect(JSON.stringify(assistantMsgs)).not.toContain(canaryB64);
        // 4. tool_calls.result_json (tool returned stored vault secret without secret refs)
        const toolRow = app.store.get("SELECT result_json FROM tool_calls WHERE task_id=?", sentInfo.taskId);
        expect(String(toolRow.result_json)).toContain("[已隐藏]");
        expect(String(toolRow.result_json)).not.toContain(canary);
        // 5. runtime.db projection_entries
        const projRows = app.runtime.projection.db.prepare("SELECT json FROM projection_entries").all();
        expect(projRows.length).toBeGreaterThan(0);
        expect(JSON.stringify(projRows)).not.toContain(canary);
        expect(JSON.stringify(projRows)).not.toContain(canaryB64);
        // 6. SSE frames
        expect(sseFrames.length).toBeGreaterThan(0);
        expect(sseFrames.join("")).not.toContain(canary);
        expect(sseFrames.join("")).not.toContain(canaryB64);
        // 8. User's own message containing a secret value is NOT rewritten (coordinator decision)
        const userSecretMsg = `我自己贴的值：${canary}`;
        fakeModel.scripts.push({ kind: "openai-text", text: "收到，不复述。" });
        const sent2 = app.agents.send(botId, userSecretMsg, "p02-msg-2");
        await until(() => app.store.get("SELECT status FROM tasks WHERE id=?", sent2.taskId)?.status === "succeeded", 15_000, "user msg task done");
        const savedUserMsg = app.store.get("SELECT content FROM agent_messages WHERE task_id=? AND role='user'", sent2.taskId);
        expect(savedUserMsg?.content).toBe(userSecretMsg);
    }, 45_000);
});
describe("P0-3: hub verifies live NexBot-launched session before cli.secret.call", () => {
    it("rejects forged, external, stopped, and post-disconnect session refs for material", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nexbot-p03-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const app = await createPersonalApp({
            dir,
            key: randomBytes(32),
            token: "owner-p03-tok",
            identity: false,
            memoryRuntime: false,
            hostDevice: false,
            // A call before the device's first session list waits for it; keep that wait short here.
            cliAgents: { secretSyncMs: 200 },
        });
        cleanups.push(() => app.close());
        const canary = `NEXBOT-P03-MAT-${randomUUID()}`;
        const item = app.vault.putDirect({
            scene: "P03 Secret",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] },
            values: { api_key: canary },
            actor: "user:test",
        });
        const { deviceId } = app.gateway.pair("P03-PC");
        const results = new Map();
        app.gateway.sendCli = (targetDeviceId, msg) => {
            if (targetDeviceId === deviceId && msg.type === "cli.secret.result") {
                results.set(msg.callId, msg);
            }
        };
        const callMaterial = async (ref) => {
            const callId = `c_${randomUUID()}`;
            app.cliHub.fromDevice(deviceId, {
                type: "cli.secret.call",
                callId,
                ref,
                command: "material",
                args: { itemId: item.id },
            });
            await until(() => results.has(callId), 3_000, `result ${callId}`);
            return results.get(callId);
        };
        const cap = { version: 1, engines: ["claude"], terminal: { name: "herdr-core", version: "0.1.21", ready: true }, features: ["models"] };
        app.cliHub.deviceOnline(deviceId, cap);
        // 1. Forged ref not registered on hub -> rejected
        const forged = await callMaterial(cliRef("claude", "forged_ghost"));
        expect(forged.ok).toBe(false);
        expect(JSON.stringify(forged)).not.toContain(canary);
        // 2. External terminal session (liveIn: "terminal", NOT NexBot-launched) -> rejected
        app.cliHub.fromDevice(deviceId, {
            type: "cli.sessions",
            full: true,
            seq: 1,
            removes: [],
            upserts: [
                {
                    engine: "claude",
                    nativeId: "ext_sess",
                    configDir: dir,
                    cwd: dir,
                    title: "External",
                    state: "idle",
                    liveIn: "terminal",
                    lastActivityAt: Date.now(),
                },
                {
                    engine: "claude",
                    nativeId: "nb_sess",
                    configDir: dir,
                    cwd: dir,
                    title: "NexBot",
                    state: "idle",
                    liveIn: "nexbot",
                    sendVia: "terminal",
                    lastActivityAt: Date.now(),
                },
            ],
        });
        const external = await callMaterial(cliRef("claude", "ext_sess"));
        expect(external.ok).toBe(false);
        expect(JSON.stringify(external)).not.toContain(canary);
        // 3. Reported as NexBot-launched, but Core never started it -> rejected; once Core's start record exists -> allowed
        const unlaunched = await callMaterial(cliRef("claude", "nb_sess"));
        expect(unlaunched.ok).toBe(false);
        expect(JSON.stringify(unlaunched)).not.toContain(canary);
        app.store.insert("cli_agent_ops", { id: `op_${randomUUID()}`, device_id: deviceId, session_key: `${deviceId}:${cliRef("claude", "nb_sess")}`, op: "start", args_json: "{}", status: "succeeded", error_code: null, created_by: "owner", created_at: Date.now(), finished_at: Date.now() });
        const liveOk = await callMaterial(cliRef("claude", "nb_sess"));
        expect(liveOk.ok).toBe(true);
        expect(liveOk.data?.values?.api_key).toBe(canary);
        // 4. Session ends (state: "stopped") -> same ref rejected
        app.cliHub.fromDevice(deviceId, {
            type: "cli.sessions",
            full: false,
            seq: 2,
            removes: [],
            upserts: [
                {
                    engine: "claude",
                    nativeId: "nb_sess",
                    configDir: dir,
                    cwd: dir,
                    title: "NexBot",
                    state: "stopped",
                    liveIn: "nexbot",
                    lastActivityAt: Date.now(),
                },
            ],
        });
        const stopped = await callMaterial(cliRef("claude", "nb_sess"));
        expect(stopped.ok).toBe(false);
        expect(JSON.stringify(stopped)).not.toContain(canary);
        // 5. Make it live again, then device goes offline and reconnects WITHOUT re-sending cli.sessions -> rejected
        app.cliHub.fromDevice(deviceId, {
            type: "cli.sessions",
            full: false,
            seq: 3,
            removes: [],
            upserts: [
                {
                    engine: "claude",
                    nativeId: "nb_sess",
                    configDir: dir,
                    cwd: dir,
                    title: "NexBot",
                    state: "idle",
                    liveIn: "nexbot",
                    sendVia: "terminal",
                    lastActivityAt: Date.now(),
                },
            ],
        });
        expect((await callMaterial(cliRef("claude", "nb_sess"))).ok).toBe(true);
        app.cliHub.deviceOffline(deviceId);
        app.cliHub.deviceOnline(deviceId, cap);
        const staleAfterReconnect = await callMaterial(cliRef("claude", "nb_sess"));
        expect(staleAfterReconnect.ok).toBe(false);
        expect(JSON.stringify(staleAfterReconnect)).not.toContain(canary);
    });
});
describe("P0-4: --fields alias must undergo identical workspace path checks as --form", () => {
    it("extracts fileArgs for --fields and --fields= and blocks out-of-workspace reads", () => {
        const parent = mkdtempSync(path.join(os.tmpdir(), "nexbot-p04-"));
        cleanups.push(() => rmSync(parent, { recursive: true, force: true }));
        const ws = path.join(parent, "workspace");
        mkdirSync(path.join(ws, ".nex-team"), { recursive: true });
        const inside = path.join(ws, ".nex-team", "form.json");
        const outside = path.join(parent, "outside.json");
        writeFileSync(inside, "[]");
        writeFileSync(outside, "[]");
        expect(parsePureNexCommand("nex secret request --scene API --fields ../outside.json")?.fileArgs).toEqual(["../outside.json"]);
        expect(parsePureNexCommand("nex secret request --scene API --fields=../outside.json")?.fileArgs).toEqual(["../outside.json"]);
        expect(parsePureNexCommand("nex secret put --scene API --fields ../outside.json")?.fileArgs).toEqual(["../outside.json"]);
        expect(parsePureNexCommand("nex secret put --scene API --fields=../outside.json")?.fileArgs).toEqual(["../outside.json"]);
        expect(parsePureNexCommand("nex secret request --scene API --form=../outside.json")?.fileArgs).toEqual(["../outside.json"]);
        expect(isSafeAutoApproveNexCommand("nex secret request --scene API --fields ../outside.json", ws)).toBe(false);
        expect(isSafeAutoApproveNexCommand("nex secret request --scene API --fields=../outside.json", ws)).toBe(false);
        expect(isSafeAutoApproveNexCommand("nex secret put --scene API --fields ../outside.json", ws)).toBe(false);
        expect(isSafeAutoApproveNexCommand("nex secret request --scene API --form ../outside.json", ws)).toBe(false);
        expect(isSafeAutoApproveNexCommand("nex secret request --scene API --fields .nex-team/form.json", ws)).toBe(true);
        expect(isSafeAutoApproveNexCommand("nex secret request --scene API --fields=.nex-team/form.json", ws)).toBe(true);
        expect(isSafeAutoApproveNexCommand('nex secret request --scene API --fields \'[{"key":"k","label":"K","type":"password"}]\'', ws)).toBe(true);
    });
});
describe("P0-5 & P0-6: Feishu URL/key leak rejection and pre-split/pre-truncation masking", () => {
    async function makeFeishuFixture() {
        const root = mkdtempSync(path.join(os.tmpdir(), "nexbot-p056-"));
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        const fake = await startFakeFeishu();
        const model = await startFakeModel();
        cleanups.push(() => fake.close(), () => model.close());
        const proxyFetch = (input, init) => fetch(String(input)
            .replaceAll("https://open.feishu.cn", fake.origin)
            .replaceAll("https://accounts.feishu.cn", fake.origin), init);
        const token = "owner-p056-tok";
        const app = await createPersonalApp({
            dir: root,
            key: randomBytes(32),
            token,
            identity: false,
            memoryRuntime: false,
            hostDevice: false,
            feishu: { registerApp: fake.registerApp, transport: fake.createTransport, fetchImpl: proxyFetch },
        });
        cleanups.push(() => app.close());
        app.store.saveConfig({ provider: "openai", endpoint: `${model.origin}/v1`, model: "fixture", apiKey: "synthetic" });
        const botId = app.store.createBot("飞书P056助手", "test");
        const reg = await fetch(`${app.origin}/api/feishu/register/start`, {
            method: "POST",
            headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
            body: JSON.stringify({ botId }),
        });
        expect(reg.status).toBe(200);
        await until(() => app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected", 10_000, "feishu");
        return { app, fake, model, botId, token };
    }
    it("P0-5: rejects Feishu requests whose path, query params, or JSON keys contain plaintext secrets", async () => {
        const f = await makeFeishuFixture();
        const canary = `NEXBOT-P05-KEY-${randomUUID().replace(/-/g, "")}`;
        const canaryB64 = Buffer.from(canary, "utf8").toString("base64");
        f.app.vault.putDirect({
            scene: "飞书泄露测试密钥",
            form: { fields: [{ key: "token", label: "Token", type: "password", required: true }] },
            values: { token: canary },
            actor: "user:test",
        });
        const connector = f.app.store.get("SELECT id, version FROM personal_connectors WHERE kind='feishu'");
        const call = { id: id(), bot_id: f.botId, task_id: "" };
        const beforeCalls = f.fake.apiCalls.length;
        // 1. Secret in path -> rejected, never sent
        await expect(f.app.feishu.execute(call, {
            action: "connector.call",
            connectorId: connector.id,
            connectorVersion: Number(connector.version),
            tool: "feishu_read",
            parameters: { path: `/open-apis/docx/v1/documents/${canary}` },
        }, async () => { })).rejects.toThrow(/密钥/);
        // 2. Secret in query value -> rejected, never sent
        await expect(f.app.feishu.execute(call, {
            action: "connector.call",
            connectorId: connector.id,
            connectorVersion: Number(connector.version),
            tool: "feishu_read",
            parameters: { path: "/open-apis/docx/v1/documents", params: { q: canary } },
        }, async () => { })).rejects.toThrow(/密钥/);
        // 3. Secret in query key -> rejected, never sent
        await expect(f.app.feishu.execute(call, {
            action: "connector.call",
            connectorId: connector.id,
            connectorVersion: Number(connector.version),
            tool: "feishu_read",
            parameters: { path: "/open-apis/docx/v1/documents", params: { [canary]: "1" } },
        }, async () => { })).rejects.toThrow(/密钥/);
        // 4. Secret (and base64 variant) in JSON body key -> rejected, never sent
        await expect(f.app.feishu.execute(call, {
            action: "connector.call",
            connectorId: connector.id,
            connectorVersion: Number(connector.version),
            tool: "feishu_write",
            parameters: { path: "/open-apis/docx/v1/documents", body: { nested: { [canary]: "ok" } } },
        }, async () => { })).rejects.toThrow(/密钥/);
        await expect(f.app.feishu.execute(call, {
            action: "connector.call",
            connectorId: connector.id,
            connectorVersion: Number(connector.version),
            tool: "feishu_write",
            parameters: { path: "/open-apis/docx/v1/documents", body: { [canaryB64]: "ok" } },
        }, async () => { })).rejects.toThrow(/密钥/);
        expect(f.fake.apiCalls.length).toBe(beforeCalls);
        expect(JSON.stringify(f.fake.apiCalls)).not.toContain(canary);
        expect(JSON.stringify(f.fake.apiCalls)).not.toContain(canaryB64);
    });
    it("P0-6: masks full text before splitting Feishu cards or truncating progress/job reports", async () => {
        const f = await makeFeishuFixture();
        const canary = "NEXBOT-P06-SPLIT-CANARY-99998888";
        const halfA = canary.slice(0, 12);
        const halfB = canary.slice(12);
        f.app.vault.putDirect({
            scene: "分片测试密钥",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] },
            values: { api_key: canary },
            actor: "user:test",
        });
        // Deliver a Feishu message so a real mapping + placeholder exists
        f.model.scripts.push({ kind: "openai-text", text: "初始回复" });
        f.fake.deliver("cli_fake", messageEvent({
            messageId: "om_p06_1",
            chatId: "oc_p06_chat",
            senderOpenId: "ou_owner",
            content: JSON.stringify({ text: "建立会话" }),
        }));
        await until(() => !!f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_p06_1'")?.task_id, 10_000, "p06 task");
        const taskId = String(f.app.store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_p06_1'").task_id);
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded", 10_000, "p06 turn 1");
        await until(() => f.fake.sent.length > 0, 10_000, "p06 sent 1");
        // 1. Long reply straddling the 3500-char card split boundary
        const longContent = "A".repeat(3500 - 12) + canary + "B".repeat(200);
        const msgIdSplit = f.app.agents.publish(f.botId, "assistant", "message", longContent, "p06:split-card", taskId);
        f.app.feishu.onPublished(f.botId, { messageId: msgIdSplit });
        await until(() => f.app.store.all("SELECT * FROM feishu_delivery_parts WHERE source_key='reply:p06:split-card'").length === 2, 10_000, "split parts enqueued");
        const splitParts = f.app.store.all("SELECT content FROM feishu_delivery_parts WHERE source_key='reply:p06:split-card' ORDER BY part");
        const combinedSplit = splitParts.map((p) => String(p.content)).join("");
        expect(combinedSplit).toContain("[已隐藏]");
        expect(combinedSplit).not.toContain(halfA);
        expect(combinedSplit).not.toContain(halfB);
        // 2. Job report straddling the 3400-char reportBody truncation boundary
        const longReport = "R".repeat(3400 - 12) + canary + "Z".repeat(200);
        const msgIdRep = f.app.agents.publish(f.botId, "assistant", "result", longReport, "job-report:p06-rep", taskId);
        f.app.feishu.onPublished(f.botId, { messageId: msgIdRep });
        await until(() => f.app.store.all("SELECT * FROM feishu_delivery_parts WHERE source_key='reply:job-report:p06-rep'").length === 1, 10_000, "report part enqueued");
        const repPart = String(f.app.store.get("SELECT content FROM feishu_delivery_parts WHERE source_key='reply:job-report:p06-rep'").content);
        expect(repPart).toContain("[已隐藏]");
        expect(repPart).not.toContain(halfA);
        // 3. Interim progress straddling the 3200-char slice boundary
        // Create a fresh unpatched placeholder for a new Feishu task
        const taskId2 = id();
        const convId = String(f.app.store.get("SELECT conversation_id FROM personal_feishu_messages WHERE message_id='om_p06_1'").conversation_id);
        f.app.store.insert("personal_feishu_messages", {
            app_id: "cli_fake",
            chat_id: "oc_p06_chat",
            message_id: "om_p06_prog",
            chat_type: "p2p",
            sender_open_id: "ou_owner",
            conversation_id: convId,
            task_id: taskId2,
            state: "routed",
            created_at: now(),
        });
        f.app.store.run("INSERT INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,content,part,operation,message_id,state,uuid,actor_open_id,audience,created_at,post_tracking_version,inline) VALUES(?,?,?,?,?,?,0,'send','om_placeholder_p06','sent',?,'ou_owner','private',?,1,0)", id(), "placeholder:cli_fake:oc_p06_chat:om_p06_prog", "cli_fake", "oc_p06_chat", convId, "{}", id().slice(0, 32), now());
        const progBefore = f.fake.sent.length;
        f.app.feishu.onTaskProgress(taskId2, "P".repeat(3200 - 12) + canary + "tail");
        await until(() => f.fake.sent.slice(progBefore).some((s) => s.path === "patch" && s.targetId === "om_placeholder_p06"), 10_000, "progress patch sent");
        const patchCall = f.fake.sent.slice(progBefore).find((s) => s.path === "patch" && s.targetId === "om_placeholder_p06");
        expect(patchCall).toBeTruthy();
        const patchJson = JSON.stringify(patchCall);
        expect(patchJson).toContain("[已隐藏]");
        expect(patchJson).not.toContain(halfA);
    }, 45_000);
});
describe("P0-7: streaming masking before truncation in web.fetch and DeviceNode.command", () => {
    it("web.fetch masks before maxChars and drops unsafe tail at MAX_BYTES", async () => {
        const canary = "NEXBOT-P07-FETCH-CANARY-77776666";
        const prefix = canary.slice(0, 10);
        const srv = await startHttpServer((req, res) => {
            if (req.url === "/char-boundary") {
                res.writeHead(200, { "Content-Type": "text/plain" });
                res.end("A".repeat(90) + canary + "B".repeat(80));
                return;
            }
            // 2 MB hard cap boundary: secret starts 10 bytes before 2 MB
            res.writeHead(200, { "Content-Type": "text/plain" });
            const padLen = 2 * 1024 * 1024 - 10;
            const chunk = Buffer.alloc(64 * 1024, "A");
            let written = 0;
            while (written + chunk.length <= padLen) {
                res.write(chunk);
                written += chunk.length;
            }
            if (padLen > written)
                res.write(Buffer.alloc(padLen - written, "A"));
            res.end(canary + "TAIL");
        });
        const { vault } = makeCore();
        const item = vault.putDirect({
            requester: "user",
            actor: "user:1",
            scene: "Truncate API",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password" }] },
            values: { api_key: canary },
        });
        const resolved = vault.resolve([{ itemId: item.id, field: "api_key" }], "bot:1", "fetch", "app");
        // 1. maxChars boundary
        const charRes = await webFetch({ url: `${srv.origin}/char-boundary`, maxChars: 100 }, undefined, { material: resolved.material, mask: resolved.mask }, { allowPrivateNetwork: true });
        expect(charRes.text).not.toContain(prefix);
        expect(charRes.text).not.toContain(canary);
        // 2. MAX_BYTES boundary
        const byteRes = await webFetch({ url: `${srv.origin}/byte-boundary`, maxChars: 100_000 }, undefined, { material: resolved.material, mask: resolved.mask }, { allowPrivateNetwork: true });
        expect(byteRes.truncated).toBe(true);
        expect(byteRes.text).not.toContain(prefix);
        expect(byteRes.text).not.toContain(canary);
    });
    it("DeviceNode device.exec masks stdout/stderr stream before char/byte caps so node_calls never stores a prefix", async () => {
        const { store, vault, botId } = makeCore();
        const canary = "NEXBOT-P07-NODE-CANARY-55554444";
        const prefix = canary.slice(0, 10);
        const item = vault.putDirect({
            requester: "user",
            actor: "user:1",
            scene: "Node Trunc Secret",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password" }] },
            values: { api_key: canary },
        });
        const gateway = new DeviceGateway(store, () => { });
        gateway.vault = vault;
        const server = createServer();
        server.on("upgrade", gateway.handleUpgrade);
        await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
        cleanups.push(async () => {
            gateway.close();
            await new Promise((resolve) => server.close(() => resolve()));
        });
        const port = server.address().port;
        const paired = gateway.pair("P07-Node");
        const nodeDir = mkdtempSync(path.join(os.tmpdir(), "nexbot-p07-node-"));
        const nodeStore = new CoreStore(nodeDir, randomBytes(32), "node-p07");
        const node = new DeviceNode(nodeStore, () => { }, false);
        cleanups.push(async () => {
            await node.close();
            nodeStore.close();
            rmSync(nodeDir, { recursive: true, force: true });
        });
        node.configure({ origin: `http://127.0.0.1:${port}`, token: paired.token, root: nodeDir, exec: true, computer: false });
        await until(() => !!store.get("SELECT policy_version FROM device_local_grants WHERE device_id=?", paired.deviceId), 5_000, "node bound");
        const convId = store.createConversation(botId, "P07");
        const taskId = id();
        const runId = id();
        const runtimeId = String(store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId).id);
        store.insert("tasks", {
            id: taskId, ...store.scope(), conversation_id: convId, bot_id: botId,
            initiated_by_session_id: store.session, authorized_session_id: store.session,
            objective: "p07", status: "running", legacy_max_model_calls: 1, legacy_max_tool_calls: 1,
            legacy_token_budget: 1, legacy_deadline_at: now() + 60_000, created_at: now(),
        });
        store.insert("task_runs", {
            id: runId, task_id: taskId, ...store.scope(), conversation_id: convId, bot_id: botId,
            runtime_session_id: runtimeId, run_no: 1, worker_instance_id: id(),
            model_connection_id: "default", model_connection_version: 1, model_id: "t", status: "active", started_at: now(),
        });
        // Write a tiny script that outputs canary straddling the 50,000-char stdout cap and 10,000-char stderr cap!
        const scriptPath = path.join(nodeDir, "emit.mjs");
        writeFileSync(scriptPath, [
            'const k = process.env.MY_KEY || "";',
            'process.stdout.write("A".repeat(49990) + k + "Z");',
            'process.stderr.write("E".repeat(9990) + k + "Z");',
        ].join("\n"));
        const callId = id();
        const cmd = process.platform === "win32"
            ? `& '${process.execPath}' '${scriptPath}'`
            : `'${process.execPath}' '${scriptPath}'`;
        const args = {
            action: "device.exec",
            deviceId: paired.deviceId,
            command: cmd,
            secretEnv: { MY_KEY: `${item.id}.api_key` },
        };
        const envelope = canonical({ version: 1, callId, botId, taskId, capability: "device.exec", targetId: paired.deviceId, arguments: args });
        store.insert("tool_calls", {
            id: callId, task_id: taskId, run_id: runId, ...store.scope(), conversation_id: convId, bot_id: botId,
            runtime_session_id: runtimeId, assistant_entry_id: "e1", provider_tool_call_id: "p1",
            tool_name: "device.exec", tool_version: "1", target_kind: "device", target_id: paired.deviceId,
            arguments_json: canonical(args), canonical_envelope: envelope, argument_hash: hash(envelope),
            status: "executing", authorization_snapshot_json: JSON.stringify({ policyVersion: 1, localPolicyVersion: 1 }), created_at: now(),
        });
        const result = (await gateway.execute(store.get("SELECT * FROM tool_calls WHERE id=?", callId), args));
        expect(result.stdout ?? "").not.toContain(prefix);
        expect(result.stderr ?? "").not.toContain(prefix);
        // Check node_calls DB has zero prefix too
        const nodeRow = node.journal.prepare("SELECT result_json FROM node_calls WHERE call_id=?").get(callId);
        expect(String(nodeRow?.result_json ?? "")).not.toContain(prefix);
    }, 20_000);
});
describe("P0-8: DeviceGateway binds secret-material capability to the current connection", () => {
    it("refuses sending secretMaterial during reconnect window before hello or when new hello omits secret-material", async () => {
        const { store, vault, botId } = makeCore();
        const canary = `NEXBOT-P08-RECONN-${randomUUID()}`;
        const item = vault.putDirect({
            requester: "user",
            actor: "user:1",
            scene: "Reconnect Secret",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password" }] },
            values: { api_key: canary },
        });
        const gateway = new DeviceGateway(store, () => { });
        gateway.vault = vault;
        const server = createServer();
        server.on("upgrade", gateway.handleUpgrade);
        await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
        cleanups.push(async () => {
            gateway.close();
            await new Promise((resolve) => server.close(() => resolve()));
        });
        const port = server.address().port;
        const paired = gateway.pair("P08-PC");
        // 1. First connection declares secret-material, persisting it in device_local_grants
        const ws1 = new WebSocket(`ws://127.0.0.1:${port}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${paired.token}` },
        });
        await new Promise((resolve, reject) => {
            ws1.once("open", resolve);
            ws1.once("error", reject);
        });
        const bound1 = new Promise((resolve) => {
            ws1.on("message", (raw) => {
                if (JSON.parse(raw.toString()).type === "bound")
                    resolve();
            });
        });
        ws1.send(JSON.stringify({
            type: "hello",
            policyVersion: 1,
            read: true,
            exec: true,
            platform: "windows",
            identity: { hostname: "pc", supported: ["device.exec", "secret-material"] },
        }));
        await bound1;
        ws1.close();
        await until(() => !gateway.sockets.has(paired.deviceId), 3_000, "ws1 closed");
        // 2. Reconnect with ws2 WITHOUT sending hello yet (DB still has stale secret-material!)
        const ws2 = new WebSocket(`ws://127.0.0.1:${port}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${paired.token}` },
        });
        cleanups.push(() => { ws2.terminate(); });
        const receivedFrames = [];
        ws2.on("message", (raw) => receivedFrames.push(raw.toString()));
        await new Promise((resolve, reject) => {
            ws2.once("open", resolve);
            ws2.once("error", reject);
        });
        await until(() => gateway.sockets.get(paired.deviceId)?.readyState === WebSocket.OPEN, 3_000, "ws2 registered");
        const convId = store.createConversation(botId, "P08");
        const taskId = id();
        const runId = id();
        const runtimeId = String(store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId).id);
        store.insert("tasks", {
            id: taskId, ...store.scope(), conversation_id: convId, bot_id: botId,
            initiated_by_session_id: store.session, authorized_session_id: store.session,
            objective: "p08", status: "running", legacy_max_model_calls: 1, legacy_max_tool_calls: 1,
            legacy_token_budget: 1, legacy_deadline_at: now() + 60_000, created_at: now(),
        });
        store.insert("task_runs", {
            id: runId, task_id: taskId, ...store.scope(), conversation_id: convId, bot_id: botId,
            runtime_session_id: runtimeId, run_no: 1, worker_instance_id: id(),
            model_connection_id: "default", model_connection_version: 1, model_id: "t", status: "active", started_at: now(),
        });
        const insertCall = (suffix) => {
            const callId = id();
            const args = { action: "device.exec", deviceId: paired.deviceId, command: "echo hi", secretEnv: { K: `${item.id}.api_key` } };
            const envelope = canonical({ version: 1, callId, botId, taskId, capability: "device.exec", targetId: paired.deviceId, arguments: args });
            store.insert("tool_calls", {
                id: callId, task_id: taskId, run_id: runId, ...store.scope(), conversation_id: convId, bot_id: botId,
                runtime_session_id: runtimeId, assistant_entry_id: `e_${suffix}`, provider_tool_call_id: `p_${suffix}`,
                tool_name: "device.exec", tool_version: "1", target_kind: "device", target_id: paired.deviceId,
                arguments_json: canonical(args), canonical_envelope: envelope, argument_hash: hash(envelope),
                status: "executing", authorization_snapshot_json: JSON.stringify({ policyVersion: 1, localPolicyVersion: 1 }), created_at: now(),
            });
            return { row: store.get("SELECT * FROM tool_calls WHERE id=?", callId), args };
        };
        // Before hello: MUST refuse and NEVER transmit canary
        const c1 = insertCall("prehello");
        await expect(gateway.execute(c1.row, c1.args)).rejects.toThrow(/请更新客户端|握手/);
        await new Promise((r) => setTimeout(r, 80));
        expect(receivedFrames.join("\n")).not.toContain(canary);
        // Send hello WITHOUT secret-material: MUST still refuse and NEVER transmit canary
        ws2.send(JSON.stringify({
            type: "hello",
            policyVersion: 1,
            read: true,
            exec: true,
            platform: "windows",
            identity: { hostname: "pc-old", supported: ["device.exec"] },
        }));
        await until(() => receivedFrames.some((f) => JSON.parse(f).type === "bound"), 3_000, "ws2 bound");
        const c2 = insertCall("oldclient");
        await expect(gateway.execute(c2.row, c2.args)).rejects.toThrow(/请更新客户端/);
        await new Promise((r) => setTimeout(r, 80));
        expect(receivedFrames.join("\n")).not.toContain(canary);
    });
});
