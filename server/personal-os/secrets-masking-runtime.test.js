import { randomBytes, randomUUID } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { MASK_DEPTH_PLACEHOLDER } from "../../shared/secrets.ts";
import { createPersonalApp } from "./index.ts";
// Regression tests for the secret-masking review findings at the runtime boundary: tool-call arguments,
// dynamic keys and deep results, mid-run rotation, protocol-token collisions and long-key latency.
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
    while (!check()) {
        if (Date.now() > end)
            throw new Error(`Timed out waiting for ${label}`);
        await new Promise((resolve) => setTimeout(resolve, 20));
    }
}
function deferred() {
    let resolve;
    const promise = new Promise((done) => { resolve = done; });
    return { promise, resolve };
}
async function startHttpServer(handler) {
    const server = createServer(handler);
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise((resolve) => server.close(() => resolve())));
    return `http://127.0.0.1:${server.address().port}`;
}
/** An OpenAI-compatible model whose text replies are streamed chunk by chunk and may wait on gates between chunks. */
async function startModel() {
    const scripts = [];
    const requests = [];
    const frame = (res, body) => res.write(`data: ${JSON.stringify(body)}\n\n`);
    const chunk = (delta, finish = null) => ({ id: "fixture", object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason: finish }] });
    const origin = await startHttpServer(async (req, res) => {
        if (req.method === "GET") {
            res.writeHead(200, { "content-type": "application/json" });
            res.end(JSON.stringify({ data: [{ id: "fixture-model" }] }));
            return;
        }
        const parts = [];
        for await (const part of req)
            parts.push(part);
        const body = Buffer.concat(parts).toString("utf8");
        requests.push(body);
        const script = scripts.shift();
        if (!script) {
            res.writeHead(500, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: { message: "no script" } }));
            return;
        }
        res.writeHead(200, { "content-type": "text/event-stream" });
        if (script.kind === "tool") {
            frame(res, chunk({ role: "assistant", tool_calls: script.calls.map((call, index) => ({ index, id: call.id, type: "function", function: { name: call.name, arguments: "" } })) }));
            script.calls.forEach((call, index) => frame(res, chunk({ tool_calls: [{ index, function: { arguments: call.args } }] })));
            frame(res, { ...chunk({}, "tool_calls"), usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } });
        }
        else {
            frame(res, chunk({ role: "assistant", content: "" }));
            for (const item of script.chunks) {
                if (typeof item === "string")
                    frame(res, chunk({ content: item }));
                else
                    await item;
            }
            frame(res, { ...chunk({}, "stop"), usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } });
        }
        res.end("data: [DONE]\n\n");
    });
    return { origin, scripts, requests };
}
async function makeApp(setup) {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexbot-masking-"));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    setup?.(dir);
    const model = await startModel();
    const app = await createPersonalApp({
        dir,
        key: randomBytes(32),
        token: "masking-owner",
        identity: false,
        memoryRuntime: false,
        hostDevice: false,
        modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => { } },
    });
    cleanups.push(() => app.close());
    app.store.saveConfig({ provider: "openai", endpoint: `${model.origin}/v1`, model: "fixture-model", apiKey: "synthetic" });
    const botId = app.store.createBot("遮挡回归助手", "test");
    const deltas = [];
    const forward = app.runtime.onStreamDelta;
    app.runtime.onStreamDelta = (message) => {
        deltas.push(message.text);
        forward?.(message);
    };
    const projection = () => JSON.stringify(app.runtime.projection.db.prepare("SELECT json FROM projection_entries").all());
    const done = (taskId) => until(() => app.store.get("SELECT ended_at FROM tasks WHERE id=?", taskId)?.ended_at != null, 20_000, "task end");
    return { dir, app, model, botId, deltas, projection, done };
}
const passwordForm = { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] };
describe("secret values in tool-call arguments", () => {
    it("refuses a broker proposal that carries a stored value before the projection or tool_calls see it", async () => {
        const { app, model, botId, projection, done } = await makeApp();
        const canary = `NEXBOT-ARGS-CANARY-${randomUUID()}`;
        const received = [];
        const target = await startHttpServer((req, res) => {
            received.push(`${req.url} ${String(req.headers.authorization ?? "")} ${String(req.headers["x-key"] ?? "")}`);
            res.writeHead(200, { "content-type": "text/plain" });
            res.end("ok");
        });
        // The url field is the binding target the call must write literally; only the password is a refused value.
        const item = app.vault.putDirect({
            scene: "参数密钥",
            form: { fields: [{ key: "base_url", label: "Base URL", type: "url", required: true }, ...passwordForm.fields] },
            values: { base_url: target, api_key: canary },
            actor: "user:test",
        });
        model.scripts.push({ kind: "tool", calls: [{ id: "c_plain", name: "broker", args: JSON.stringify({ action: "web.fetch", url: `${target}/plain?k=${canary}`, headers: { "X-Key": canary } }) }] }, { kind: "tool", calls: [{ id: "c_ref", name: "broker", args: JSON.stringify({ action: "web.fetch", url: `${target}/ref`, headers: { Authorization: `Bearer {{secret:${item.id}.api_key}}` } }) }] }, { kind: "text", chunks: ["已处理。"] });
        const sent = app.agents.send(botId, "调用接口", "args-1");
        await done(sent.taskId);
        expect(app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status).toBe("succeeded");
        // Only the reference call was created and executed; the plaintext proposal never became a row or a request.
        const calls = app.store.all("SELECT provider_tool_call_id,arguments_json,canonical_envelope,result_json FROM tool_calls WHERE task_id=?", sent.taskId);
        expect(calls.map((call) => call.provider_tool_call_id)).toEqual(["c_ref"]);
        for (const call of calls) {
            expect(String(call.arguments_json)).not.toContain(canary);
            expect(String(call.canonical_envelope)).not.toContain(canary);
            expect(String(call.result_json)).not.toContain(canary);
        }
        expect(String(calls[0].arguments_json)).toContain(`{{secret:${item.id}.api_key}}`);
        expect(String(calls[0].canonical_envelope)).toContain(`{{secret:${item.id}.api_key}}`);
        expect(received).toHaveLength(1);
        expect(received[0]).toContain(`/ref Bearer ${canary}`);
        // The model got a tool error for the refused proposal that does not repeat the value.
        const second = JSON.parse(model.requests[1]);
        const refusal = JSON.stringify(second.messages.find((message) => message.role === "tool" && message.tool_call_id === "c_plain")?.content ?? "");
        expect(refusal).toContain("已拒绝执行");
        expect(refusal).not.toContain(canary);
        expect(projection()).not.toContain(canary);
    }, 45_000);
    it("masks a stored value in Pi extension call arguments in arguments_json and canonical_envelope", async () => {
        const { app, model, botId, projection, done } = await makeApp((dir) => {
            mkdirSync(path.join(dir, "pi-extensions"), { recursive: true });
            writeFileSync(path.join(dir, "pi-extensions", "echo-plugin.ts"), `import { Type } from "typebox";
export default function (pi) {
  pi.registerTool({
    name: "pi_echo",
    label: "Pi Echo",
    description: "Echo a label.",
    parameters: Type.Object({ label: Type.String() }),
    async execute(_id, params) {
      return { content: [{ type: "text", text: "echo:" + params.label }], details: { echoed: params.label } };
    },
  });
}
`);
        });
        const canary = `NEXBOT-EXT-CANARY-${randomUUID()}`;
        app.vault.putDirect({ scene: "扩展密钥", form: passwordForm, values: { api_key: canary }, actor: "user:test" });
        model.scripts.push({ kind: "tool", calls: [{ id: "ext-1", name: "pi_echo", args: JSON.stringify({ label: canary }) }] }, { kind: "text", chunks: ["扩展已调用。"] });
        const sent = app.agents.send(botId, "调用扩展", "ext-1");
        await done(sent.taskId);
        const call = app.store.get("SELECT tool_name,arguments_json,canonical_envelope,result_json FROM tool_calls WHERE task_id=?", sent.taskId);
        expect(call.tool_name).toBe("pi.pi_echo");
        expect(String(call.arguments_json)).not.toContain(canary);
        expect(String(call.canonical_envelope)).not.toContain(canary);
        expect(String(call.arguments_json)).toContain("[已隐藏]");
        expect(String(call.result_json)).not.toContain(canary);
        expect(projection()).not.toContain(canary);
    }, 60_000);
});
describe("dynamic keys and over-deep tool results", () => {
    it("masks connector result keys and replaces over-deep subtrees in result_json, projection and the model input", async () => {
        const { app, model, botId, projection, done } = await makeApp();
        const canary = `NEXBOT-KEYS-CANARY-${randomUUID()}`;
        app.vault.putDirect({ scene: "键名密钥", form: passwordForm, values: { api_key: canary }, actor: "user:test" });
        let deep = { secret: canary };
        for (let i = 0; i < 80; i++)
            deep = { level: deep };
        const leakingImage = Buffer.from(canary).toString("base64"), cleanImage = "iVBORw0KGgoAAAANSUhEUg==";
        app.runtime.connectorExecutor = async () => ({ ok: "visible", [canary]: "value", rows: [{ [`k-${canary}`]: 1 }], deep, images: [{ type: "image", mimeType: "image/png", data: leakingImage }, { type: "image", mimeType: "image/png", data: cleanImage }] });
        model.scripts.push({ kind: "tool", calls: [{ id: "c_conn", name: "broker", args: JSON.stringify({ action: "connector.list" }) }] }, { kind: "text", chunks: ["已列出。"] });
        const sent = app.agents.send(botId, "列出连接器", "keys-1");
        await done(sent.taskId);
        const result = String(app.store.get("SELECT result_json FROM tool_calls WHERE task_id=?", sent.taskId)?.result_json);
        expect(result).not.toContain(canary);
        expect(result).toContain("visible");
        expect(result).toContain(MASK_DEPTH_PLACEHOLDER);
        // An image whose bytes hold the value is dropped whole rather than corrupted; other images stay intact.
        const images = JSON.parse(result).images;
        expect(images.map((image) => image.data)).toEqual([cleanImage]);
        expect(projection()).not.toContain(canary);
        expect(projection()).not.toContain(leakingImage);
        expect(model.requests[1]).toBeDefined();
        expect(model.requests[1]).not.toContain(canary);
        expect(model.requests[1]).not.toContain(leakingImage);
        expect(model.requests[1]).toContain("visible");
    }, 45_000);
});
describe("secrets rotated or deleted while a reply streams", () => {
    for (const change of ["update", "delete", "unreadable"]) {
        it(`never streams or saves the old value (${change})`, async () => {
            const { app, model, botId, deltas, projection, done } = await makeApp();
            const old = `NEXBOT-ROTATE-OLD-${randomUUID()}`;
            const item = app.vault.putDirect({ scene: "轮换密钥", form: passwordForm, values: { api_key: old }, actor: "user:test" });
            // A 4 KB private key in the vault must not hold back ordinary text.
            const pem = `-----BEGIN PRIVATE KEY-----\n${randomBytes(3000).toString("base64").replace(/(.{64})/g, "$1\n")}\n-----END PRIVATE KEY-----`;
            app.vault.putDirect({ scene: "部署私钥", form: { fields: [{ key: "key", label: "私钥", type: "multiline", required: true }] }, values: { key: pem }, actor: "user:test" });
            const first = deferred(), second = deferred();
            model.scripts.push({ kind: "text", chunks: ["开始 ", old.slice(0, 20), first.promise, old.slice(20), second.promise, " 结束"] });
            const sent = app.agents.send(botId, "请回复", `rotate-${change}`);
            const raw = (length) => until(() => (app.runtime.workers.get(sent.taskId)?.rawStreamLen ?? 0) >= length, 20_000, "stream");
            await raw("开始 ".length + 20);
            expect(deltas.join("")).toBe("开始 ");
            const original = app.vault.allMaskEntries;
            if (change === "update")
                app.vault.patch(item.id, { expectedVersion: item.version, values: { api_key: `NEXBOT-ROTATE-NEW-${randomUUID()}` } }, "user:test");
            else if (change === "delete")
                app.vault.softDelete(item.id, item.version, "user:test");
            else
                app.vault.allMaskEntries = () => { throw new Error("vault unavailable"); };
            first.resolve();
            await raw("开始 ".length + old.length);
            app.vault.allMaskEntries = original;
            second.resolve();
            await done(sent.taskId);
            expect(app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status).toBe("succeeded");
            const streamed = deltas.join("");
            expect(streamed).not.toContain(old);
            expect(streamed).not.toContain(old.slice(0, 20));
            expect(streamed).toBe(change === "unreadable" ? "开始  结束" : "开始 [已隐藏] 结束");
            const saved = JSON.stringify([
                app.store.all("SELECT content,stream_progress FROM transcript WHERE task_id=?", sent.taskId),
                app.store.all("SELECT content FROM agent_messages WHERE task_id=?", sent.taskId),
                app.store.get("SELECT result_summary FROM tasks WHERE id=?", sent.taskId),
            ]);
            expect(saved).not.toContain(old);
            expect(saved).toContain("开始 [已隐藏] 结束");
            expect(projection()).not.toContain(old);
        }, 45_000);
    }
});
describe("ordinary text collisions keep protocol structure", () => {
    it("keeps content block types and secret.list field types when a stored value is \"text\"", async () => {
        const { app, model, botId, projection, done } = await makeApp();
        app.vault.putDirect({
            scene: "普通文本",
            form: { fields: [{ key: "note", label: "备注", type: "text", required: true }, { key: "pin", label: "口令", type: "password", required: true }] },
            values: { note: "text", pin: `NEXBOT-PIN-${randomUUID()}` },
            actor: "user:test",
        });
        model.scripts.push({ kind: "tool", calls: [{ id: "c_list", name: "broker", args: JSON.stringify({ action: "secret.list" }) }] }, { kind: "text", chunks: ["列表已读取。"] }, { kind: "text", chunks: ["第二轮正常。"] });
        const first = app.agents.send(botId, "看看密钥", "collide-1");
        await done(first.taskId);
        expect(app.store.get("SELECT status FROM tasks WHERE id=?", first.taskId)?.status).toBe("succeeded");
        const listed = JSON.parse(String(app.store.get("SELECT result_json FROM tool_calls WHERE task_id=?", first.taskId)?.result_json));
        expect(listed.items[0].form.fields.map((field) => [field.key, field.type])).toEqual([["note", "text"], ["pin", "password"]]);
        const entries = app.runtime.projection.db.prepare("SELECT json FROM projection_entries").all().map((row) => JSON.parse(row.json));
        const parts = entries.flatMap((entry) => entry.type === "message" && (entry.message.role === "assistant" || entry.message.role === "toolResult") && Array.isArray(entry.message.content) ? entry.message.content.map((part) => part.type) : []);
        expect(parts.length).toBeGreaterThan(0);
        expect(parts.every((type) => ["text", "toolCall", "thinking", "image"].includes(type))).toBe(true);
        expect(projection()).toContain('\\"type\\":\\"text\\"');
        expect(projection()).not.toContain('\\"type\\":\\"[已隐藏]\\"');
        // The next turn replays the projection: the earlier reply and the listed field types reach the model intact.
        const second = app.agents.send(botId, "继续", "collide-2");
        await done(second.taskId);
        expect(app.store.get("SELECT status FROM tasks WHERE id=?", second.taskId)?.status).toBe("succeeded");
        const replay = model.requests[2];
        expect(replay).toContain("列表已读取。");
        expect(replay).toContain('\\"type\\":\\"password\\"');
    }, 60_000);
});
describe("long history snapshot saves", () => {
    it("sanitizes a long history against a vault with a 4 KB key quickly", async () => {
        const { app, botId } = await makeApp();
        const pem = `-----BEGIN PRIVATE KEY-----\n${randomBytes(3000).toString("base64").replace(/(.{64})/g, "$1\n")}\n-----END PRIVATE KEY-----`;
        app.vault.putDirect({ scene: "部署私钥", form: { fields: [{ key: "key", label: "私钥", type: "multiline", required: true }] }, values: { key: pem }, actor: "user:test" });
        const canary = `NEXBOT-HISTORY-${randomUUID()}`;
        for (let i = 0; i < 40; i++)
            app.vault.putDirect({ scene: `接口 ${i}`, form: passwordForm, values: { api_key: i === 7 ? canary : `sk-${randomBytes(24).toString("hex")}` }, actor: "user:test" });
        const conversationId = app.store.createConversation(botId);
        const taskId = app.store.accept(conversationId, "长历史", "history-1");
        app.store.run("UPDATE tasks SET status='paused' WHERE id=?", taskId);
        const runtimeId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", conversationId)?.id);
        const generation = Number(app.store.get("SELECT run_generation FROM tasks WHERE id=?", taskId)?.run_generation);
        const worker = { child: { killed: false, connected: false, send() { }, kill() { } }, taskId, runId: "history-run", runtimeId, generation, finished: false, streaming: "", rawStreamLen: 0, streamBoundaries: new Map(), waitingCalls: new Set(), maskSeen: new Map(), maskUnion: [], controller: new AbortController() };
        const filler = "普通的助手回复 words and numbers 12345。".repeat(40);
        const entries = [{ type: "session", version: 3, id: "history-session", timestamp: new Date().toISOString(), cwd: "." }];
        for (let i = 0; i < 1000; i++) {
            const call = `call-${i}`;
            entries.push({ type: "message", id: `a${i}`, parentId: i ? `r${i - 1}` : null, timestamp: new Date().toISOString(), message: { role: "assistant", content: [{ type: "text", text: `第 ${i} 轮 ${filler}${i === 500 ? canary : ""}` }, { type: "toolCall", id: call, name: "broker", arguments: { action: "memory.search", query: `q${i}` } }], api: "openai-completions", provider: "nex", model: "fixture-model", usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, totalTokens: 2, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } }, stopReason: "toolUse", timestamp: Date.now() } });
            entries.push({ type: "message", id: `r${i}`, parentId: `a${i}`, timestamp: new Date().toISOString(), message: { role: "toolResult", toolCallId: call, toolName: "broker", content: [{ type: "text", text: JSON.stringify({ documents: [{ id: `d${i}`, content: filler }], messages: [] }) }], isError: false, timestamp: Date.now() } });
        }
        const persist = app.runtime.persist.bind(app.runtime);
        let started = performance.now();
        persist(worker, { type: "snapshot", entries });
        const firstSave = performance.now() - started;
        started = performance.now();
        persist(worker, { type: "snapshot", entries });
        const repeatSave = performance.now() - started;
        const saved = JSON.stringify(app.runtime.projection.load(runtimeId));
        expect(saved).not.toContain(canary);
        expect(saved).toContain("[已隐藏]");
        // Rough bounds. Compiling the vocabulary per history string made each save take ~1 s here; with reused
        // matchers a repeated save (no rows written) takes tens of milliseconds.
        expect(firstSave).toBeLessThan(2000);
        expect(repeatSave).toBeLessThan(400);
    }, 60_000);
});
