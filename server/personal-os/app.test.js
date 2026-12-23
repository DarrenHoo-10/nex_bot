import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync, copyFileSync, existsSync, unlinkSync, realpathSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { request as httpRequest } from "node:http";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { pathToFileURL } from "node:url";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
import { hash, id } from "./store.ts";
import { nextDaily } from "./routines.ts";
import { evaluateTool } from "./policy.ts";
import { changeSkill, listSkills, readBotSkill, skillRead } from "./skills.ts";
import { createClientNode } from "./client-node.ts";
import { pruneCoreCalls, pruneNodeCalls, retentionKey } from "./call-retention.ts";
import { ClientSync } from "./sync.ts";
function pdfFixture(content) {
    const stream = `BT /F1 12 Tf 60 750 Td (${content}) Tj ET`;
    const objects = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>", "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`];
    let document = "%PDF-1.4\n", positions = [0];
    for (const [index, object] of objects.entries()) {
        positions.push(Buffer.byteLength(document));
        document += `${index + 1} 0 obj\n${object}\nendobj\n`;
    }
    const offset = Buffer.byteLength(document);
    document += `xref\n0 6\n0000000000 65535 f \n${positions.slice(1).map((p) => String(p).padStart(10, "0") + " 00000 n ").join("\n")}\ntrailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${offset}\n%%EOF\n`;
    return Buffer.from(document);
}
const startApp = process.env.NEX_TEST_BUNDLE ? (await import(pathToFileURL(path.resolve(process.env.NEX_TEST_BUNDLE)).href)).createPersonalApp : createPersonalApp;
const createApp = (options) => startApp({ ...options, memoryRuntime: false, identity: false });
const fixtures = [];
const wait = async (check, milliseconds = 25_000) => {
    const deadline = Date.now() + milliseconds;
    while (!check()) {
        for (const f of fixtures)
            for (const app of f.apps) {
                const failed = app.store.get("SELECT result_summary FROM tasks WHERE status='failed' ORDER BY created_at DESC LIMIT 1");
                if (failed)
                    throw new Error("Fixture task failed: " + failed.result_summary + " " + JSON.stringify({ fixtureModelPort: f.fake.port, modelRequests: f.fake.requests.length }));
            }
        if (Date.now() > deadline)
            throw new Error("Fixture timeout: " + JSON.stringify(fixtures.map((f) => ({ requests: f.fake.requests.length, tasks: f.apps.map((a) => a.store.all("SELECT status,result_summary FROM tasks")), invocations: f.apps.map((a) => a.store.all("SELECT purpose,status FROM model_invocations")) }))));
        await new Promise((resolve) => setTimeout(resolve, 30));
    }
};
async function fixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-personal-fixture-")), key = randomBytes(32), token = "synthetic-desktop-token";
    const fake = await startFakeModel();
    const app = await createApp({ dir: path.join(root, "core"), key, token });
    const owned = { root, apps: [app], fake };
    fixtures.push(owned);
    app.store.saveConfig({ provider: "openai", endpoint: fake.origin + "/v1", model: "fake", apiKey: "synthetic-model-key" });
    for (const name of ["Alpha", "Beta", "Gamma"])
        app.store.createBot(name);
    const bots = app.store.all("SELECT * FROM bots");
    app.agents.updatePolicy({ id: bots[0].id, version: 1, tools: ["memory.search", "memory.read", "memory.write", "memory.delete", "agent.directory", "agent.delegate", "device.list", "device.read", "device.exec"] });
    const conversation = app.store.createConversation(String(bots[0].id));
    return { root, key, token, fake, app, owned, bots, conversation };
}
afterEach(async () => {
    for (const fixture of fixtures.splice(0)) {
        for (const app of fixture.apps.splice(0))
            await app.close();
        await fixture.fake.close();
        if (!path.basename(fixture.root).startsWith("nex-personal-fixture-") || path.dirname(fixture.root).toLowerCase() !== os.tmpdir().toLowerCase())
            throw new Error("Unsafe fixture cleanup");
        rmSync(fixture.root, { recursive: true, force: true });
    }
});
function approval(app) { return app.store.get("SELECT * FROM approvals WHERE status='pending' ORDER BY created_at DESC"); }
function pendingCleanup(app, botId) {
    const doc = app.runtime.memory.write(botId, { title: "合成待清理记忆", content: "用于验证危险清理审批" });
    return { action: "memory.delete", documentId: doc.documentId, expectedVersion: doc.version };
}
/** The main chat hands device.computer, image.generate and agent.delegate to a background job; these run in one. */
function sendJob(app, botId, text, clientId) {
    return app.jobs.start({ botId, title: text, prompt: text, sourceKey: `test-job:${clientId}` });
}
describe("Personal AI OS production workflows in isolated fixtures", () => {
    it("gives an image read from a device to the model as an image and shows it in the chat", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        const shared = path.join(f.root, "shared-images");
        mkdirSync(shared);
        const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==", "base64");
        writeFileSync(path.join(shared, "截图.png"), png);
        f.app.node.configure({ ...f.app.node.config, root: shared });
        await wait(() => f.app.node.status === "已连接" && f.app.gateway.inventory()[0]?.granted.read === true);
        const [device] = f.app.gateway.inventory();
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "read-image", name: "broker", args: JSON.stringify({ action: "device.read", deviceId: device.id, path: "截图.png" }) }] }, { kind: "openai-text", text: "看到了图片" });
        const taskId = f.app.agents.send(botId, "看看这张截图", "device-image-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        const call = f.app.store.get("SELECT id,result_json FROM tool_calls WHERE task_id=? AND tool_name='device.read'", taskId);
        const result = JSON.parse(String(call.result_json));
        expect(result).toMatchObject({ path: "截图.png", mime: "image/png", size: png.length });
        expect(Buffer.from(result.images[0].data, "base64").equals(png)).toBe(true);
        const message = f.app.store.get("SELECT content FROM agent_messages WHERE source_key=?", `image:${call.id}`);
        expect(String(message.content)).toMatch(/^!\[截图\.png\]\(\/api\/attachments\/[a-zA-Z0-9-]+\)$/);
        const attachment = String(message.content).match(/attachments\/([a-zA-Z0-9-]+)/)[1];
        const response = await fetch(`${f.app.origin}/api/attachments/${attachment}`, { headers: { Authorization: "Bearer " + f.token } });
        expect(Buffer.from(await response.arrayBuffer()).equals(png)).toBe(true);
    });
    it("stores one device result, expires details and summaries, and still acknowledges a late duplicate", async () => {
        const { app, bots, fake } = await fixture(), store = app.store, journal = app.node.journal;
        await wait(() => app.node.status === "已连接");
        const deviceId = app.gateway.hostDeviceId;
        fake.scripts.push({ kind: "openai-tool", calls: [{ id: "info", name: "broker",
                    args: JSON.stringify({ action: "device.info", deviceId }) }] }, { kind: "openai-text", text: "完成" });
        const { taskId } = app.agents.send(String(bots[1].id), "查询设备信息", "receipt-retention");
        await wait(() => store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        const call = store.get("SELECT * FROM tool_calls WHERE task_id=?", taskId);
        await wait(() => !!journal.prepare("SELECT 1 FROM node_calls WHERE call_id=? AND result_acknowledged_at IS NOT NULL").get(call.id));
        const local = journal.prepare("SELECT * FROM node_calls WHERE call_id=?").get(call.id);
        expect(store.get("SELECT result_json,result_in_tool FROM device_calls WHERE id=?", call.id)).toMatchObject({ result_json: "null", result_in_tool: 1 });
        expect(store.get("SELECT result_json FROM device_call_receipts WHERE id=?", call.id)?.result_json).toBe(call.result_json);
        const base = Math.max(Number(local.result_acknowledged_at), Number(store.get("SELECT ended_at FROM tasks WHERE id=?", taskId).ended_at));
        const day = 86_400_000;
        const sync = new ClientSync(store);
        const before = sync.snapshot();
        expect(sync.pruneCalls(base + 6 * day)).toBe(false);
        expect(sync.snapshot().callRetention).toBeUndefined();
        expect(store.get("SELECT retention_stage FROM tool_calls WHERE id=?", call.id)?.retention_stage).toBe(0);
        expect(sync.pruneCalls(base + 7 * day)).toBe(true);
        expect(sync.event(before.cursor).callRetention).toEqual({ since: before.privacyEpoch, tasks: [taskId] });
        expect(store.get("SELECT * FROM tool_calls WHERE id=?", call.id)).toMatchObject({ retention_stage: 1, arguments_json: "{}", canonical_envelope: "{}", status: "succeeded", tool_name: "device.info" });
        expect(store.get("SELECT result_json FROM device_call_receipts WHERE id=?", call.id)?.result_json).not.toBe(call.result_json);
        // An unacknowledged executor must keep the original bytes regardless of age.
        journal.prepare("UPDATE node_calls SET result_acknowledged_at=NULL WHERE call_id=?").run(call.id);
        pruneNodeCalls(journal, base + 31 * day);
        expect(journal.prepare("SELECT result_json FROM node_calls WHERE call_id=?").get(call.id)?.result_json).toBe(local.result_json);
        journal.prepare("UPDATE node_calls SET result_acknowledged_at=? WHERE call_id=?").run(base, call.id);
        pruneNodeCalls(journal, base + 7 * day);
        expect(journal.prepare("SELECT 1 FROM node_calls WHERE call_id=?").get(call.id)).toBeUndefined();
        expect(journal.prepare("SELECT capability FROM node_call_summaries WHERE call_id=?").get(call.id)?.capability).toBe("device.info");
        pruneNodeCalls(journal, base + 30 * day);
        expect(sync.pruneCalls(base + 30 * day)).toBe(true);
        expect(sync.snapshot().callRetention?.since).toBe(before.privacyEpoch);
        store.run("UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1");
        expect(sync.snapshot().callRetention).toBeUndefined();
        expect(journal.prepare("SELECT 1 FROM node_call_summaries WHERE call_id=?").get(call.id)).toBeUndefined();
        expect(store.get("SELECT 1 FROM tool_calls WHERE id=? AND retention_stage<2", call.id)).toBeUndefined();
        expect(store.get("SELECT 1 FROM retired_call_keys WHERE digest=?", retentionKey("proposal", call.runtime_session_id, call.assistant_entry_id, call.provider_tool_call_id))).toBeTruthy();
        const ws = app.gateway.sockets.get(deviceId);
        let acknowledged = false;
        const receive = (raw, binary) => {
            if (binary)
                return;
            const frame = JSON.parse(raw.toString());
            if (frame.type === "ack" && frame.callId === call.id && frame.resultHash === local.result_hash)
                acknowledged = true;
        };
        const socket = app.node.socket;
        socket.on("message", receive);
        try {
            ws.emit("message", Buffer.from(JSON.stringify({ type: "result", callId: call.id, argumentHash: call.argument_hash,
                resultHash: local.result_hash, result: JSON.parse(String(local.result_json)) })), false);
            await wait(() => acknowledged);
        }
        finally {
            socket.off("message", receive);
        }
        expect(store.get("SELECT 1 FROM device_calls WHERE id=?", call.id)).toBeUndefined();
    });
    it("runs parallel calls to one device one after another instead of rejecting the second", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        const [device] = f.app.gateway.inventory();
        // The delay is what makes the calls overlap; full access keeps it from waiting on approval.
        f.app.agents.updateApprovalMode({ id: botId, mode: "full", version: 1 });
        const slow = process.platform === "win32" ? "Start-Sleep -Milliseconds 700; 'first'" : "sleep 0.7; echo first";
        const fast = process.platform === "win32" ? "'second'" : "echo second";
        f.fake.scripts.push({ kind: "openai-tool", calls: [
                { id: "parallel-a", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: device.id, command: slow }) },
                { id: "parallel-b", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: device.id, command: fast }) },
            ] }, { kind: "openai-text", text: "两条命令都完成" });
        const taskId = f.app.agents.send(botId, "同时运行两条命令", "parallel-device-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        const calls = f.app.store.all("SELECT status,result_json FROM tool_calls WHERE task_id=? AND tool_name='device.exec' ORDER BY created_at,rowid", taskId);
        expect(calls.map((call) => call.status)).toEqual(["succeeded", "succeeded"]);
        expect(calls.map((call) => JSON.parse(String(call.result_json)).stdout.trim())).toEqual(["first", "second"]);
    });
    it("registers the primary computer with default shell/computer capabilities and a separate shared folder, exposes actual device metadata and keeps its ID through restart", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        const [device] = f.app.gateway.inventory();
        expect(device).toMatchObject({ role: "core", online: true, granted: { info: true, read: true, exec: true, computer: f.app.node.computer.available() }, identity: { architecture: os.arch(), os: os.type(), release: os.release() } });
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "inventory", name: "broker", args: JSON.stringify({ action: "device.inventory" }) }] }, { kind: "openai-tool", calls: [{ id: "info", name: "broker", args: JSON.stringify({ action: "device.info", deviceId: device.id }) }] }, { kind: "openai-text", text: "主电脑识别完成" });
        const taskId = f.app.agents.send(botId, "识别主电脑", "inventory-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        expect(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE task_id=? AND tool_name='device.info'", taskId)?.result_json)).toContain(os.release());
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "default-terminal", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: device.id, command: process.platform === "win32" ? "Convert-Path ." : "pwd" }) }] }, { kind: "openai-text", text: "终端无需共享目录" });
        const terminal = f.app.agents.send(botId, "查看默认工作目录", "default-terminal-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", terminal)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        const result = JSON.parse(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE task_id=?", terminal)?.result_json));
        expect(result).toMatchObject({ code: 0, timedOut: false });
        // Resolve symlinks and compare with the host's path semantics (Windows ignores casing).
        expect(path.relative(realpathSync.native(os.homedir()), realpathSync.native(result.stdout.trim()))).toBe("");
        expect(f.app.node.config.root).toBe(os.homedir());
        expect(f.app.store.all("SELECT * FROM approvals")).toHaveLength(0);
        const policyVersion = f.app.node.config.policyVersion;
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        await wait(() => reopened.node.status === "已连接");
        expect(reopened.gateway.inventory()[0]).toMatchObject({ id: device.id, role: "core", granted: { read: true, exec: true, computer: reopened.node.computer.available() } });
        expect(reopened.node.config.policyVersion).toBe(policyVersion);
        const scope = JSON.parse(String(reopened.store.get("SELECT scope_json FROM device_local_grants WHERE device_id=?", device.id).scope_json));
        reopened.store.run("UPDATE device_local_grants SET scope_json=? WHERE device_id=?", JSON.stringify({ ...scope, info: false, read: true }), device.id);
        const state = await fetch(reopened.origin + "/api/state", { headers: { Authorization: "Bearer " + f.token } }).then((response) => response.json());
        expect(state.directory.find((bot) => bot.id === botId).capabilities).toContain("device.read");
        expect(state.directory.find((bot) => bot.id === botId).capabilities).toContain("device.info");
    }, 60_000);
    it("upgrades an untouched previous default policy, preserves identical user-edited restrictions and freezes the shipped migration", async () => {
        const f = await fixture(), untouched = String(f.bots[1].id), edited = String(f.bots[2].id);
        // Pin the no-exec policy accepted by migration 8 before group tools were introduced.
        const tools = [
            "memory.search", "memory.reflect", "memory.read", "memory.write", "memory.delete", "memory.forget",
            "secret.list", "secret.request", "secret.reveal", "secret.rename", "secret.delete",
            "agent.directory", "agent.delegate", "agent.create", "agent.update", "agent.feishuDelivery",
            "todo.list", "todo.save", "todo.delete", "routine.list", "routine.save", "routine.toggle", "routine.run",
            "device.inventory", "device.info", "device.list", "device.read", "device.computer", "skill.list", "skill.read",
            "connector.list", "connector.tools", "connector.call", "attachment.read", "sticker.save",
            "image.models", "image.generate", "html.render", "web.fetch", "tool.search",
            "cli.list", "cli.read", "cli.start", "cli.send", "cli.interrupt",
        ];
        f.app.agents.updatePolicy({ id: edited, version: 1, tools });
        f.app.store.run("UPDATE bot_policies SET policy_json=? WHERE bot_id=?", JSON.stringify({ tools }), untouched);
        const previousHash = f.app.store.get("SELECT checksum FROM schema_migrations WHERE version=7")?.checksum;
        f.app.node.configure({ ...f.app.node.config, exec: false, computer: false });
        f.app.store.run("DELETE FROM schema_migrations WHERE version=8");
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        await wait(() => reopened.node.status === "已连接");
        expect(reopened.node.config).toMatchObject({ exec: true, computer: reopened.node.computer.available(), root: os.homedir() });
        expect(JSON.parse(String(reopened.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", untouched)?.policy_json)).tools).toContain("device.exec");
        expect(JSON.parse(String(reopened.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", edited)?.policy_json)).tools).not.toContain("device.exec");
        expect(reopened.store.get("SELECT checksum FROM schema_migrations WHERE version=7")?.checksum).toBe(previousHash);
    });
    it("releases an old pending read-only terminal approval after restart and executes its original call once", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        // Simulate the former blanket approval at the proposal boundary without
        // changing the immutable arguments, envelope or Pi source entry.
        const propose = f.app.runtime.propose.bind(f.app.runtime);
        f.app.runtime.propose = (worker, event) => {
            const call = propose(worker, event);
            if (call.provider_tool_call_id !== "legacy-pending-query")
                return call;
            f.app.store.insert("approvals", { id: id(), tool_call_id: call.id, ...f.app.store.scope(), argument_hash: call.argument_hash, bot_policy_version: JSON.parse(String(call.authorization_snapshot_json)).policyVersion, status: "pending", created_at: Date.now(), expires_at: Date.now() + 60_000 });
            f.app.store.run("UPDATE tool_calls SET status='awaiting_approval' WHERE id=?", call.id);
            f.app.store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", call.task_id);
            return f.app.store.get("SELECT * FROM tool_calls WHERE id=?", call.id);
        };
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "legacy-pending-query", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: f.app.gateway.hostDeviceId, command: process.platform === "win32" ? "Convert-Path ." : "pwd" }) }] }, { kind: "openai-text", text: "旧版终端查询已继续" });
        const taskId = f.app.agents.send(botId, "合成旧版终端查询", "legacy-pending-query-input").taskId;
        await wait(() => !!approval(f.app));
        const old = approval(f.app);
        expect(f.app.node.journal.prepare("SELECT COUNT(*) n FROM node_calls WHERE capability='device.exec'").get()?.n).toBe(0);
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        await wait(() => reopened.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        expect(reopened.store.get("SELECT status FROM approvals WHERE id=?", old.id)?.status).toBe("cancelled");
        expect(reopened.store.get("SELECT status FROM tool_calls WHERE id=?", old.tool_call_id)?.status).toBe("succeeded");
        expect(reopened.node.journal.prepare("SELECT COUNT(*) n FROM node_calls WHERE capability='device.exec'").get()?.n).toBe(1);
    }, 60_000);
    it("does not silently execute a legacy GUI input whose effect was never classified", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        f.app.node.computer.available = () => true;
        f.app.node.configure({ ...f.app.node.config, computer: true });
        await wait(() => f.app.node.status === "已连接" && f.app.gateway.inventory()[0].granted.computer);
        // Simulate the former blanket approval at the proposal boundary without
        // changing the immutable arguments, envelope or Pi source entry.
        const propose = f.app.runtime.propose.bind(f.app.runtime);
        f.app.runtime.propose = (worker, event) => {
            const call = propose(worker, event);
            if (call.provider_tool_call_id !== "legacy-pending-gui")
                return call;
            f.app.store.insert("approvals", { id: id(), tool_call_id: call.id, ...f.app.store.scope(), argument_hash: call.argument_hash, bot_policy_version: JSON.parse(String(call.authorization_snapshot_json)).policyVersion, status: "pending", created_at: Date.now(), expires_at: Date.now() + 60_000 });
            f.app.store.run("UPDATE tool_calls SET status='awaiting_approval' WHERE id=?", call.id);
            f.app.store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", call.task_id);
            return f.app.store.get("SELECT * FROM tool_calls WHERE id=?", call.id);
        };
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "legacy-pending-gui", name: "broker", args: JSON.stringify({ action: "device.computer", deviceId: f.app.gateway.hostDeviceId, operation: "press_key", parameters: { pid: 999999, window_id: 777777, key: "Enter" } }) }] }, { kind: "openai-text", text: "合成旧操作未执行" });
        const taskId = sendJob(f.app, botId, "合成旧版未知影响输入", "legacy-pending-gui-input").taskId;
        await wait(() => !!approval(f.app));
        const old = approval(f.app);
        expect(f.app.node.journal.prepare("SELECT COUNT(*) n FROM node_calls WHERE capability='device.computer'").get()?.n).toBe(0);
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        expect(reopened.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status).toBe("awaiting_approval");
        expect(reopened.store.get("SELECT status FROM approvals WHERE id=?", old.id)?.status).toBe("pending");
        expect(reopened.store.get("SELECT status FROM tool_calls WHERE id=?", old.tool_call_id)?.status).toBe("awaiting_approval");
        expect(reopened.node.journal.prepare("SELECT COUNT(*) n FROM node_calls WHERE capability='device.computer'").get()?.n).toBe(0);
    }, 60_000);
    it("discusses a tool without executing it, preserves the rejection for replay and audits only the accepted decision", async () => {
        const { app, fake, bots, token } = await fixture(), botId = String(bots[1].id);
        const skillId = id();
        changeSkill(app.store, botId, skillId, { action: "skill.create", title: "合成技能", content: "保留" });
        app.agents.updateApprovalMode({ id: botId, mode: "standard", version: 1 });
        fake.scripts.push({ kind: "openai-tool", calls: [{ id: "discuss", name: "broker", args: JSON.stringify({ action: "skill.delete", skillId, expectedVersion: 1 }) }] }, { kind: "openai-text", text: "等你回复" });
        const { taskId } = app.agents.send(botId, "清理技能", id());
        await wait(() => !!approval(app));
        const pending = approval(app);
        const decide = (action, allow = false, authenticated = true) => fetch(app.origin + "/api/approvals", {
            method: "POST", headers: { "Content-Type": "application/json", ...(authenticated ? { Authorization: "Bearer " + token } : {}) },
            body: JSON.stringify({ id: pending.id, hash: pending.argument_hash, allow, action }),
        });
        expect((await decide("discuss", false, false)).status).toBe(401);
        expect((await decide("discuss", true)).status).toBe(400);
        expect((await decide("skip")).status).toBe(400);
        expect(approval(app).id).toBe(pending.id);
        expect((await decide("discuss")).status).toBe(200);
        await wait(() => app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        expect((await decide("discuss")).status).toBe(400);
        expect(app.store.get("SELECT status FROM approvals WHERE id=?", pending.id)?.status).toBe("rejected");
        const call = app.store.get("SELECT * FROM tool_calls WHERE id=?", pending.tool_call_id);
        const error = "用户想先讨论，暂不执行，请等待用户的下一条消息。";
        expect(call.status).toBe("rejected");
        expect(app.runtime.replayToolResult(call)).toEqual({ error });
        expect(call.result_hash).toBe(hash(String(call.result_json)));
        expect(fake.requests.at(-1)?.body).toContain(error);
        expect(readBotSkill(app.store, botId, skillId).content).toBe("保留");
        const audits = app.store.all("SELECT details_json FROM audit_records WHERE action='approval.decide' AND entity_id=?", pending.id);
        expect(audits).toHaveLength(1);
        expect(JSON.parse(String(audits[0].details_json))).toMatchObject({ action: "discuss", allow: false, remember: false });
    }, 40_000);
    it.each(["discuss", "skip"])("settles a choice once with %s as the owner's next input", async (askAction) => {
        const { app, fake, bots, token } = await fixture(), botId = String(bots[1].id);
        fake.scripts.push({ kind: "openai-tool", calls: [{ id: "choice", name: "broker", args: JSON.stringify({
                        action: "ask.choice", title: "选哪个", fields: [{ label: "甲" }, { label: "乙" }],
                    }) }] }, { kind: "openai-text", text: "等你选择" }, { kind: "openai-text", text: "收到" });
        const { taskId } = app.agents.send(botId, "给两个选项", id());
        await wait(() => app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded" && !app.runtime.workers.size);
        const askId = app.store.get("SELECT id FROM tool_calls WHERE task_id=? AND tool_name='ask.choice' AND status='succeeded'", taskId).id;
        const clientId = id();
        const answer = (extra = {}) => fetch(app.origin + "/api/agents/input", {
            method: "POST", headers: { "Content-Type": "application/json", Authorization: "Bearer " + token },
            body: JSON.stringify({ botId, askId, askAction, clientId, text: "不会发送此文本", ...extra }),
        });
        expect((await answer({ botId: bots[2].id })).status).toBe(400);
        const response = await answer();
        expect(response.status).toBe(202);
        const sent = await response.json();
        expect((await answer()).status).toBe(202);
        expect((await answer({ clientId: id() })).status).toBe(400);
        await wait(() => app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status === "succeeded");
        const text = askAction === "discuss" ? "用户想先讨论，暂不执行，请等待用户的下一条消息。" : "用户跳过了本次提问，请按你的最佳判断继续。";
        expect(app.store.get("SELECT role,content FROM agent_messages WHERE id=?", sent.messageId)).toMatchObject({ role: "user", content: text });
        expect(fake.requests.at(-1)?.body).toContain(text);
        const audits = app.store.all("SELECT details_json FROM audit_records WHERE action='ask.decide' AND entity_id=?", askId);
        expect(audits).toHaveLength(1);
        expect(JSON.parse(String(audits[0].details_json))).toMatchObject({ action: askAction, messageId: sent.messageId });
    }, 60_000);
    it("manages private skills through the broker across a Core restart", async () => {
        const f = await fixture(), bot = String(f.bots[1].id), peer = String(f.bots[2].id);
        let app = f.app;
        const script = (action, fields = {}) => ({
            kind: "openai-tool", calls: [{ id: id(), name: "broker", args: JSON.stringify({ action, ...fields }) }],
        });
        const send = (calls) => {
            f.fake.scripts.push(...calls, { kind: "openai-text", text: "已处理" });
            return app.agents.send(bot, "管理我的周报技能", id()).taskId;
        };
        const result = (task, action) => JSON.parse(String(app.store.get("SELECT result_json FROM tool_calls WHERE task_id=? AND tool_name=? AND status='succeeded'", task, action)?.result_json));
        const finish = async (task) => {
            await wait(() => app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
            await wait(() => !app.runtime.workers.size);
        };
        const create = send([script("tool.search", { query: "skill." }), script("skill.create", { title: "周报", content: "先汇总进展" })]);
        await finish(create);
        expect(result(create, "tool.search").items.map((item) => item.action)).toEqual(expect.arrayContaining(["skill.list", "skill.read", "skill.create", "skill.update", "skill.delete"]));
        const { id: skillId, version } = result(create, "skill.create");
        expect(version).toBe(1);
        await app.close();
        f.owned.apps.splice(0, 1);
        app = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(app);
        const update = send([script("skill.list"), script("skill.update", { skillId, expectedVersion: version, content: "按项目汇总进展" }), script("skill.read", { skillId })]);
        await finish(update);
        expect(result(update, "skill.list").skills).toContainEqual({ id: skillId, version, title: "周报", builtin: false, actions: [] });
        expect(result(update, "skill.read")).toMatchObject({ id: skillId, title: "周报", content: "按项目汇总进展", version: 2 });
        expect(listSkills(app.store, bot, { limit: 6 }).nextOffset).toBe(6);
        expect(listSkills(app.store, bot, { offset: 6, limit: 1 })).toMatchObject({ skills: [{ id: skillId }], nextOffset: null });
        expect(listSkills(app.store, peer, {}).skills.some(s => s.id === skillId)).toBe(false);
        expect(() => readBotSkill(app.store, peer, skillId)).toThrow("不存在");
        for (const action of ["skill.update", "skill.delete"]) {
            expect(() => evaluateTool(app.store, bot, { action, skillId, expectedVersion: 1 })).toThrow("版本");
            expect(() => evaluateTool(app.store, peer, { action, skillId, expectedVersion: 2 })).toThrow("不存在");
            expect(() => evaluateTool(app.store, bot, { action, skillId: "devices", expectedVersion: 1 })).toThrow("只读");
        }
        expect(evaluateTool(app.store, bot, { action: "skill.delete", skillId, expectedVersion: 2 }).approvalRequired).toBe(false);
        app.agents.updateApprovalMode({ id: bot, mode: "standard", version: 1 });
        const remove = send([script("skill.delete", { skillId, expectedVersion: 2 }), script("skill.list")]);
        await wait(() => !!approval(app));
        expect(readBotSkill(app.store, bot, skillId).content).toBe("按项目汇总进展");
        const pending = approval(app);
        app.runtime.decide(String(pending.id), String(pending.argument_hash), true);
        await finish(remove);
        expect(result(remove, "skill.delete")).toEqual({ id: skillId, deleted: true });
        expect(result(remove, "skill.list").skills.map((s) => s.id)).not.toContain(skillId);
        expect(() => readBotSkill(app.store, bot, skillId)).toThrow("不存在");
    }, 90_000);
    it("reads generic bundled skills without agents by profession and keeps edited restrictions during migration", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        // This assistant predates universal skills and has no device or skill grants.
        f.app.store.run("UPDATE bot_policies SET policy_json=? WHERE bot_id=?", JSON.stringify({ tools: [] }), botId);
        const response = await fetch(f.app.origin + "/api/agents/skills", { headers: { Authorization: "Bearer " + f.token } });
        expect(response.status).toBe(200);
        const picker = await response.json();
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "skills", name: "broker", args: JSON.stringify({ action: "skill.list" }) }] }, { kind: "openai-tool", calls: [{ id: "read-skill", name: "broker", args: JSON.stringify({ action: "skill.read", skillId: "devices" }) }] }, { kind: "openai-text", text: "设备技能已读" });
        const taskId = f.app.agents.send(botId, "了解内置技能", "skills-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        const skills = JSON.parse(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE task_id=? AND tool_name='skill.list'", taskId)?.result_json));
        expect(skills.skills.map((skill) => skill.id)).toEqual(["devices", "computer", "memory", "collaboration", "routines", "agent-reach"]);
        expect(picker.skills.map(skill => skill.name)).toEqual(skills.skills.map((skill) => skill.id));
        expect(() => skillRead("../unknown")).toThrow("技能不存在");
        const reach = skillRead("agent-reach").content;
        expect(reach).toContain("broker(action=device.exec");
        expect(reach).toContain("## 参考：social");
        expect(reach).not.toMatch(/Administrator|127\.0\.0\.1:12001/);
        expect(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE task_id=? AND tool_name='skill.read'", taskId)?.result_json)).toContain("主设备会自动登记");
        f.app.agents.updatePolicy({ id: botId, version: 1, tools: ["agent.directory"] });
        f.app.store.run("DELETE FROM schema_migrations WHERE version=7");
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        expect(JSON.parse(String(reopened.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", botId)?.policy_json)).tools).toEqual(["agent.directory", "image.models", "image.generate", "html.render", "web.fetch", "tool.search", "skill.list", "skill.read"]);
    }, 60_000);
    it("runs ordinary computer input automatically and approves dangerous effects only in the executing Agent, returning screenshot images to the vision model", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        f.app.node.computer.available = () => true;
        const executed = [];
        f.app.node.computer.execute = async (operation) => { executed.push(operation); return { text: operation === "get_window_state" ? "合成窗口" : "合成输入已执行", images: operation === "get_window_state" ? [{ type: "image", mimeType: "image/png", data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aSu8AAAAASUVORK5CYII=" }] : [], isError: false, errorCode: undefined, structured: undefined }; };
        f.app.node.configure({ ...f.app.node.config, computer: true });
        await wait(() => f.app.node.status === "已连接" && f.app.gateway.inventory()[0].granted.computer);
        const deviceId = f.app.gateway.hostDeviceId;
        const parameters = { pid: 123, window_id: 456 };
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "observe", name: "broker", args: JSON.stringify({ action: "device.computer", deviceId, operation: "get_window_state", parameters }) }] }, { kind: "openai-text", text: "合成窗口已观察" });
        const observed = sendJob(f.app, botId, "观察合成窗口", "computer-observe").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", observed)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        const messages = JSON.parse(f.fake.requests.at(-1).body).messages;
        expect(JSON.stringify(messages)).toContain("data:image/png;base64,");
        expect(f.app.store.all("SELECT * FROM approvals")).toHaveLength(0);
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "input", name: "broker", args: JSON.stringify({ action: "device.computer", deviceId, operation: "type_text", parameters: { ...parameters, text: "合成文本" } }) }] }, { kind: "openai-text", text: "输入结果已处理" });
        const input = sendJob(f.app, botId, "输入合成文本", "computer-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", input)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        expect(executed).toEqual(["get_window_state", "type_text"]);
        expect(f.app.store.all("SELECT * FROM approvals")).toHaveLength(0);
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "auto-dangerous", name: "broker", args: JSON.stringify({ action: "device.computer", deviceId, risk: "dangerous", riskReason: "合成危险提交", operation: "press_key", parameters: { ...parameters, key: "Enter" } }) }] }, { kind: "openai-text", text: "输入已直接执行" });
        const dangerousTask = sendJob(f.app, botId, "合成危险输入", "computer-dangerous").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", dangerousTask)?.status === "succeeded");
        expect(f.app.store.all("SELECT * FROM approvals")).toHaveLength(0);
        expect(executed).toEqual(["get_window_state", "type_text", "press_key"]);
        await wait(() => !f.app.runtime.workers.size);
        f.app.node.computer.execute = async () => ({ unknown: true, error: "合成 Native 输入中断", images: [] });
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "unknown-input", name: "broker", args: JSON.stringify({ action: "device.computer", deviceId, operation: "type_text", parameters: { ...parameters, text: "合成不确定输入" } }) }] });
        const unknownTask = sendJob(f.app, botId, "合成中断输入", "computer-unknown").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", unknownTask)?.status === "needs_reconciliation");
        expect(f.app.node.publicState().unknownCalls).toHaveLength(1);
        expect(f.app.store.get("SELECT status FROM tool_calls WHERE task_id=?", unknownTask)?.status).toBe("unknown");
        const later = Date.now() + 31 * 86_400_000;
        pruneCoreCalls(f.app.store, later);
        pruneNodeCalls(f.app.node.journal, later);
        expect(f.app.node.publicState().unknownCalls).toHaveLength(1);
        expect(f.app.store.get("SELECT retention_stage FROM tool_calls WHERE task_id=?", unknownTask)?.retention_stage).toBe(0);
    }, 60_000);
    it("handles a missing historical write receipt after the original device is revoked", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        f.app.node.computer.available = () => true;
        f.app.node.configure({ ...f.app.node.config, computer: true });
        await wait(() => f.app.node.status === "已连接" && f.app.gateway.inventory()[0].granted.computer);
        const deviceId = f.app.gateway.hostDeviceId;
        let finish;
        const gate = new Promise(resolve => { finish = resolve; });
        f.app.node.computer.execute = async () => { await gate; return { text: "合成输入", images: [], isError: false, structured: undefined, errorCode: undefined }; };
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "write", name: "broker",
                    args: JSON.stringify({ action: "device.computer", deviceId, operation: "type_text", parameters: { text: "合成输入", pid: 123, window_id: 456 } }) }] });
        try {
            const old = f.app.agents.send(botId, "输入文字", "old-write");
            await wait(() => !!f.app.node.activeCall);
            f.app.runtime.cancel(old.taskId);
            await wait(() => !f.app.runtime.workers.size);
            f.app.store.run("UPDATE devices SET status='revoked',revoked_at=? WHERE id=?", Date.now(), deviceId);
            f.fake.scripts.push({ kind: "openai-text", text: "可以继续整理已有记录" });
            const next = f.app.agents.send(botId, "整理已有记录", "after-device-change");
            expect(next.conversationId).toBe(old.conversationId);
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", next.taskId)?.status === "succeeded");
            expect(f.fake.requests.at(-1).body).toContain("核实前请勿重复执行");
            expect(f.app.store.all("SELECT delivery_count FROM device_calls")).toEqual([{ delivery_count: 1 }]);
        }
        finally {
            finish();
        }
    }, 60_000);
    it("continues an owner conversation after losing a window read and accepts its late receipt", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        await wait(() => f.app.node.status === "已连接");
        f.app.node.computer.available = () => true;
        f.app.node.configure({ ...f.app.node.config, computer: true });
        await wait(() => f.app.node.status === "已连接" && f.app.gateway.inventory()[0].granted.computer);
        const deviceId = f.app.gateway.hostDeviceId;
        let finishRead;
        const gate = new Promise(resolve => { finishRead = resolve; });
        let executions = 0;
        f.app.node.computer.execute = async () => {
            executions++;
            f.app.gateway.sockets.get(deviceId).terminate();
            await gate;
            return { text: "合成窗口列表", images: [], isError: false, structured: undefined, errorCode: undefined };
        };
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "windows", name: "broker", args: JSON.stringify({ action: "device.computer", deviceId, operation: "list_windows" }) }] }, { kind: "openai-text", text: "暂时无法读取原电脑的窗口" }, { kind: "openai-text", text: "继续整理之前的记录" });
        try {
            const first = f.app.agents.send(botId, "查看窗口", "lost-read");
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", first.taskId)?.status === "succeeded");
            expect(f.fake.requests.at(-1).body).toContain("读取结果");
            expect(f.app.store.get("SELECT status FROM tool_calls WHERE task_id=?", first.taskId)?.status).toBe("unknown");
            const next = f.app.agents.send(botId, "整理之前的记录", "independent-followup");
            expect(next.conversationId).toBe(first.conversationId);
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", next.taskId)?.status === "succeeded");
        }
        finally {
            finishRead();
        }
        await wait(() => f.app.store.get("SELECT status FROM device_calls")?.status === "succeeded");
        expect(executions).toBe(1);
    }, 60_000);
    it("forgets a task-derived routine, its receipt and future wakeup along with the source message", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        const args = { action: "routine.save", name: "合成待忘计划", prompt: "记得合成银杉会面地点", scheduleKind: "once", delaySeconds: 120 };
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "forget-routine", name: "broker", args: JSON.stringify(args) }] }, { kind: "openai-text", text: "合成银杉计划已建立" });
        const task = f.app.agents.send(botId, "合成银杉会面，两分钟后提醒", "forget-routine-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        const plan = f.app.runtime.memory.privacy.preview(botId, { query: "合成银杉" });
        f.app.runtime.memory.forget(botId, { query: "合成银杉" }, plan.revision);
        expect(f.app.routines.list()[0]).toMatchObject({ enabled: 0, prompt: "[已遗忘]", name: "[已遗忘]", next_due_at: null });
        expect(f.app.store.get("SELECT result_json FROM routine_tool_receipts")?.result_json).toBe('{"forgotten":true}');
        f.app.routines.tick(Date.now() + 130_000);
        expect(f.app.store.all("SELECT * FROM routine_occurrences")).toHaveLength(0);
    }, 60_000);
    it.skipIf(!process.env.NEX_TEST_LEGACY_04_BUNDLE)("migrates a 0.4 Core in place, upgrading standard policies and preserving custom restrictions and memory", async () => {
        const f = await fixture(), dir = path.join(f.root, "legacy-migration");
        const legacy = (await import(pathToFileURL(path.resolve(process.env.NEX_TEST_LEGACY_04_BUNDLE)).href)).createPersonalApp;
        const old = await legacy({ dir, key: f.key, token: f.token, memoryRuntime: false });
        let standard, restricted, original, edited;
        try {
            standard = old.store.createBot("合成标准 Agent");
            restricted = old.store.createBot("合成受限 Agent");
            original = old.store.createBot("合成最早默认 Agent");
            edited = old.store.createBot("合成手改旧配置 Agent");
            const originalTools = ["memory.search", "memory.read", "memory.write", "agent.delegate", "device.read", "device.list", "device.exec"];
            old.store.run("UPDATE bot_policies SET policy_json=? WHERE bot_id=?", JSON.stringify({ tools: originalTools }), original);
            old.agents.updatePolicy({ id: edited, version: 1, tools: originalTools });
            old.agents.updatePolicy({ id: restricted, version: 1, tools: ["agent.directory"] });
            old.runtime.memory.write(standard, { title: "合成旧记忆", content: "旧记忆应保留" });
        }
        finally {
            await old.close();
        }
        const upgraded = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(upgraded);
        expect(upgraded.store.get("SELECT MAX(version) version FROM schema_migrations")?.version).toBe(9);
        expect(JSON.parse(String(upgraded.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", standard)?.policy_json)).tools).toContain("routine.save");
        expect(JSON.parse(String(upgraded.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", restricted)?.policy_json)).tools).toEqual(["agent.directory"]);
        expect(JSON.parse(String(upgraded.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", original)?.policy_json)).tools).toContain("routine.save");
        expect(JSON.parse(String(upgraded.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", edited)?.policy_json)).tools).not.toContain("routine.save");
        expect(upgraded.runtime.memory.list(standard).some((m) => m.title === "合成旧记忆")).toBe(true);
        expect(upgraded.store.all("PRAGMA foreign_key_check")).toEqual([]);
    });
    it("runs a thin Device Node without a Core database, grants only its own directory and saves ordinary files without approval", async () => {
        const f = await fixture(), shared = path.join(f.root, "thin-shared"), dir = path.join(f.root, "thin-client");
        mkdirSync(shared);
        writeFileSync(path.join(shared, "client.txt"), "合成客户端文件");
        const startNode = process.env.NEX_TEST_CLIENT_BUNDLE ? (await import(pathToFileURL(path.resolve(process.env.NEX_TEST_CLIENT_BUNDLE)).href)).createClientNode : createClientNode;
        const client = startNode(dir, randomBytes(32), () => { }, f.app.origin);
        try {
            const pair = f.app.gateway.pair("Thin fixture");
            client.node.configure({ origin: f.app.origin, token: pair.token, root: shared });
            await wait(() => client.node.status === "已连接");
            expect(client.node.publicState()).toMatchObject({ exec: true, computer: client.node.computer.available() });
            expect(existsSync(path.join(dir, "core.db"))).toBe(false);
            expect(existsSync(path.join(dir, "memory"))).toBe(false);
            f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "thin-read", name: "broker", args: JSON.stringify({ action: "device.read", deviceId: pair.deviceId, path: "client.txt" }) }] }, { kind: "openai-text", text: "合成文件已读" });
            const readTask = f.app.agents.send(String(f.bots[0].id), "读客户端文件", "thin-read-input").taskId;
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", readTask)?.status === "succeeded");
            expect(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE task_id=?", readTask)?.result_json)).toContain("合成客户端文件");
            await wait(() => !f.app.runtime.workers.size);
            f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "thin-exec", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: pair.deviceId, command: process.platform === "win32" ? "Set-Content -LiteralPath marker.txt -Value synthetic" : "printf synthetic > marker.txt" }) }] }, { kind: "openai-text", text: "合成命令已批准执行" });
            const taskId = f.app.agents.send(String(f.bots[0].id), "执行客户端命令", "thin-exec-input").taskId;
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
            expect(JSON.parse(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='thin-exec'")?.result_json))).toMatchObject({ code: 0, timedOut: false });
            expect(readFileSync(path.join(shared, "marker.txt"), "utf8").trim()).toBe("synthetic");
            expect(approval(f.app)).toBeUndefined();
            expect(f.app.store.all("SELECT id FROM approvals")).toHaveLength(0);
            await wait(() => !f.app.runtime.workers.size);
            f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "thin-delete", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: pair.deviceId, risk: "standard", command: process.platform === "win32" ? "Remove-Item -LiteralPath marker.txt" : "rm marker.txt" }) }] }, { kind: "openai-text", text: "已删除合成文件" });
            const deleteTask = f.app.agents.send(String(f.bots[0].id), "删除合成文件", "thin-delete-input").taskId;
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", deleteTask)?.status === "succeeded");
            expect(approval(f.app)).toBeUndefined();
            expect(JSON.parse(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='thin-delete'")?.result_json))).toMatchObject({ code: 0, timedOut: false });
            expect(existsSync(path.join(shared, "marker.txt"))).toBe(false);
        }
        finally {
            await client.close();
        }
    }, 60_000);
    it("creates a generic chat routine with a Core-relative deadline and survives a lost acknowledgement without duplicating it", async () => {
        const f = await fixture(), botId = String(f.bots[1].id), start = Date.now();
        const args = { action: "routine.save", name: "合成两分钟提醒", prompt: "发送合成你好", scheduleKind: "once", delaySeconds: 120 };
        f.fake.scripts.push({ kind: "openai-tool", text: "正在设置提醒。", calls: [{ id: "fixture-schedule", name: "broker", args: JSON.stringify(args) }] }, { kind: "openai-text", text: "已安排两分钟后的提醒" });
        const taskId = f.app.agents.send(botId, "两分钟后向我问好", "fixture-schedule-input").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", taskId)?.status === "succeeded");
        expect(f.app.agents.messages(botId).find(message => message.role === "assistant" && message.task_id === taskId))
            .toMatchObject({ content: "已安排两分钟后的提醒", stream_progress: "正在设置提醒。" });
        const row = f.app.store.get("SELECT * FROM agent_routines WHERE bot_id=?", botId);
        expect(Number(row.next_due_at)).toBeGreaterThanOrEqual(start + 120_000);
        expect(Number(row.next_due_at)).toBeLessThan(Date.now() + 120_100);
        expect(f.app.store.all("SELECT * FROM approvals")).toHaveLength(0);
        const call = f.app.store.get("SELECT * FROM tool_calls WHERE task_id=?", taskId);
        expect(f.app.routines.tool(call, args)).toMatchObject({ scheduled: true });
        expect(f.app.store.all("SELECT * FROM agent_routines")).toHaveLength(1);
        expect(() => f.app.routines.tool({ ...call, argument_hash: "different" }, args)).toThrow("身份冲突");
        await wait(() => !f.app.runtime.workers.size);
        f.fake.scripts.push({ kind: "openai-text", text: "合成你好，到时间了" });
        f.app.routines.tick(Number(row.next_due_at));
        await wait(() => f.app.store.get("SELECT status FROM routine_occurrences")?.status === "succeeded" || f.app.store.get("SELECT status FROM tasks WHERE id=(SELECT task_id FROM routine_occurrences)")?.status === "succeeded");
        expect(f.app.agents.messages(botId).some((m) => String(m.content).includes("合成你好，到时间了"))).toBe(true);
        expect(f.app.store.all("SELECT * FROM routine_occurrences")).toHaveLength(1);
    }, 60_000);
    it("issues independent client sessions, preserves them through Core restart, rejects device credentials and revokes one client only", async () => {
        const f = await fixture();
        const owner = { Authorization: `Bearer ${f.token}`, "Content-Type": "application/json" };
        const invite = await (await fetch(f.app.origin + "/api/clients/invite", { method: "POST", headers: owner, body: JSON.stringify({ name: "合成设备" }) })).json();
        const login = async (code) => await fetch(f.app.origin + "/api/client/login", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ code, name: "合成客户端" }) });
        const one = await (await login(invite.code)).json();
        expect(one.sessionId).toBeTruthy();
        expect((await login(invite.code)).status).toBe(400);
        const secondInvite = await (await fetch(f.app.origin + "/api/clients/invite", { method: "POST", headers: owner, body: JSON.stringify({ name: "合成第二设备" }) })).json();
        const two = await (await login(secondInvite.code)).json();
        expect(one.sessionId).not.toBe(two.sessionId);
        const device = f.app.gateway.pair("合成设备节点");
        expect((await fetch(f.app.origin + "/api/state", { headers: { Authorization: `Bearer ${device.token}` } })).status).toBe(401);
        const coreId = one.coreId;
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const restarted = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: "new-synthetic-boot-token" });
        f.owned.apps.push(restarted);
        for (const client of [one, two]) {
            const response = await fetch(restarted.origin + "/api/state", { headers: { Authorization: `Bearer ${client.token}` } });
            expect(response.status).toBe(200);
            expect((await response.json()).sync.coreId).toBe(coreId);
        }
        await fetch(restarted.origin + "/api/clients/revoke", { method: "POST", headers: { ...owner, Authorization: "Bearer new-synthetic-boot-token" }, body: JSON.stringify({ sessionId: one.sessionId }) });
        expect((await fetch(restarted.origin + "/api/state", { headers: { Authorization: `Bearer ${one.token}` } })).status).toBe(401);
        expect((await fetch(restarted.origin + "/api/state", { headers: { Authorization: `Bearer ${two.token}` } })).status).toBe(200);
        const wrongHost = await new Promise((resolve, reject) => { const request = httpRequest(restarted.origin + "/api/state", { headers: { Authorization: `Bearer ${two.token}`, Host: "attacker.example" } }, (response) => { response.resume(); response.once("end", () => resolve(response.statusCode)); }); request.once("error", reject); request.end(); });
        expect(wrongHost).toBe(403);
        expect((await fetch(restarted.origin + "/api/clients/invite", { method: "POST", headers: { ...owner, Authorization: `Bearer ${two.token}`, Origin: "https://attacker.example" }, body: JSON.stringify({ name: "bad" }) })).status).toBe(403);
    });
    it("replays a message gap larger than one page and advances the privacy fence when an old message is redacted", async () => {
        const f = await fixture(), botId = String(f.bots[1].id);
        for (let i = 0; i < 450; i++)
            f.app.agents.publish(botId, "assistant", "message", `合成消息 ${i}`, `sync-fixture:${i}`);
        const headers = { Authorization: `Bearer ${f.token}` };
        const state = await (await fetch(f.app.origin + "/api/state", { headers })).json();
        let after = 0;
        const seen = [];
        for (let page = 0; page < 3; page++) {
            const feed = await (await fetch(f.app.origin + `/api/agents/messages?bot=${botId}&after=${after}`, { headers })).json();
            seen.push(...feed.messages.map((m) => m.id));
            after = Number(feed.messages.at(-1)?.seq);
            if (!feed.hasMore)
                break;
        }
        expect(seen).toHaveLength(450);
        expect(new Set(seen).size).toBe(450);
        const first = f.app.store.get("SELECT id FROM agent_messages WHERE bot_id=? AND seq=1", botId);
        f.app.store.run("UPDATE agent_messages SET content='[已遗忘]' WHERE id=?", first.id);
        const newer = await (await fetch(f.app.origin + "/api/state", { headers })).json();
        expect(newer.sync.removed).toEqual([{ epoch: newer.sync.privacyEpoch, ids: [first.id] }]);
        expect(newer.sync.privacyEpoch).toBeGreaterThan(state.sync.privacyEpoch);
        expect(newer.sync.cursor).toBeGreaterThan(state.sync.cursor);
        const abort = new AbortController();
        const stream = await fetch(f.app.origin + "/api/events?after=999999999", { headers, signal: abort.signal });
        const chunk = await stream.body.getReader().read();
        abort.abort();
        expect(Buffer.from(chunk.value).toString()).toContain('"reset":true');
        expect(f.app.store.all("SELECT * FROM sync_events").every((event) => !JSON.stringify(event).includes("合成消息"))).toBe(true);
    });
    it("offers a summary state without memory bodies or the finished-work journal", async () => {
        const f = await fixture(), botId = String(f.bots[0].id), headers = { Authorization: `Bearer ${f.token}` };
        f.app.runtime.memory.write(botId, { title: "合成摘要记忆", content: "这段正文不应出现在手机轮询里" });
        const full = await (await fetch(f.app.origin + "/api/state", { headers })).json();
        expect(full.view).toBeUndefined();
        expect(full.memories.some((memory) => memory.content?.includes("这段正文不应出现在手机轮询里"))).toBe(true);
        expect(Array.isArray(full.journal)).toBe(true);
        const summary = await (await fetch(f.app.origin + "/api/state?view=summary", { headers })).json();
        expect(summary.view).toBe("summary");
        expect(summary.memories).toHaveLength(full.memories.length);
        expect(summary.memories.every((memory) => memory.content === undefined)).toBe(true);
        expect(summary.journal).toBeUndefined();
        expect(summary.bots).toHaveLength(full.bots.length);
        expect(summary.tasks).toHaveLength(full.tasks.length);
        // The cursor keeps moving with background memory bookkeeping, so it is a
        // monotonic marker rather than a constant between two reads.
        expect(summary.sync.cursor).toBeGreaterThanOrEqual(full.sync.cursor);
        // An unknown view is not an error: the default body is what a client that
        // did not understand this Core would have asked for anyway.
        const unknown = await (await fetch(f.app.origin + "/api/state?view=everything", { headers })).json();
        expect(unknown.view).toBeUndefined();
        expect(Array.isArray(unknown.journal)).toBe(true);
    });
    it("forgets causal A2A copies and Pi context, then reapplies tombstones to an older restored Core database", async () => {
        const f = await fixture(), sender = String(f.bots[0].id), peer = String(f.bots[1].id);
        const memory = f.app.runtime.memory;
        const note = memory.write(sender, { title: "合成计划", content: "雪鹭计划在周二举行会议" });
        const retained = memory.write(peer, { title: "无关记忆", content: "同伴喜欢盆栽" });
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "forget-a2a", name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: peer, message: "请整理雪鹭会议计划" }) }] }, { kind: "openai-text", text: "雪鹭计划是周二开会" }, { kind: "openai-text", text: "同伴确认雪鹭计划周二开会" });
        const task = sendJob(f.app, sender, "请同伴确认会议安排", "forget-source-owner").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        const link = f.app.store.get("SELECT * FROM a2a_messages");
        const old = path.join(f.root, "before-forget.db");
        f.app.store.db.exec(`VACUUM INTO '${old.replace(/'/g, "''")}'`);
        // A keyword forget takes the matching answer's task along, and with it the delegated copy (causal closure).
        const selector = { query: "雪鹭" }, plan = memory.privacy.preview(sender, selector);
        expect(plan.documents).toContain(note.documentId);
        expect(plan.tasks).toContain(link.child_task_id);
        expect(plan.bots).toContain(peer);
        memory.forget(sender, selector, plan.revision);
        expect(f.app.agents.search(peer, "雪鹭")).toEqual([]);
        expect(f.app.store.all("SELECT * FROM transcript WHERE content LIKE '%雪鹭%' OR content LIKE '%周二%'")).toHaveLength(0);
        expect(f.app.store.all("SELECT payload,result FROM a2a_messages").every((row) => !JSON.stringify(row).includes("雪鹭"))).toBe(true);
        expect(f.app.runtime.projection.db.prepare("SELECT COUNT(*) n FROM projections").get()?.n).toBe(0);
        expect(f.app.runtime.projection.db.prepare("SELECT COUNT(*) n FROM projection_entries").get()?.n).toBe(0);
        expect(memory.read(peer, String(retained.documentId)).content).toBe("同伴喜欢盆栽");
        expect(() => f.app.store.run("UPDATE conversation_inputs SET content_json='{}' WHERE task_id=?", task)).toThrow("immutable");
        await f.app.close();
        f.owned.apps.splice(f.owned.apps.indexOf(f.app), 1);
        const core = path.join(f.root, "core", "core.db");
        for (const file of [core + "-wal", core + "-shm"])
            if (existsSync(file))
                unlinkSync(file);
        copyFileSync(old, core);
        const restored = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(restored);
        expect(restored.agents.search(sender, "雪鹭")).toEqual([]);
        expect(restored.agents.search(peer, "雪鹭")).toEqual([]);
        expect(restored.runtime.memory.list(sender).some((row) => row.id === note.documentId)).toBe(false);
        expect(restored.store.all("SELECT * FROM memory_forgotten_tasks").length).toBeGreaterThan(1);
        expect(restored.store.all("PRAGMA foreign_key_check")).toEqual([]);
        expect(f.fake.requests).toHaveLength(3);
    }, 60_000);
    it("forgets a document from memory only: the conversations that read it stay", async () => {
        const f = await fixture(), bot = String(f.bots[0].id);
        const memory = f.app.runtime.memory;
        const doc = memory.write(bot, { title: "合成清单", content: "青鸾清单放在第三个抽屉" });
        f.fake.scripts.push({ kind: "openai-text", text: "好的" });
        const task = sendJob(f.app, bot, "看看清单在哪", "forget-document-only").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        memory.consume(task, [String(doc.documentId)]);
        expect(memory.privacy.preview(bot, { query: "青鸾" }).tasks).toContain(task);
        const selector = { documentId: doc.documentId }, plan = memory.privacy.preview(bot, selector);
        expect(plan).toMatchObject({ documents: [doc.documentId], messages: [], tasks: [], bots: [] });
        expect(memory.forget(bot, selector, plan.revision)).toMatchObject({ status: "completed", documents: 1, messages: 0 });
        expect(memory.list(bot).some((row) => row.id === doc.documentId)).toBe(false);
        expect(f.app.store.get("SELECT content FROM memory_content WHERE document_id=?", doc.documentId)?.content).toBe("");
        expect(f.app.store.get("SELECT task_id FROM memory_forgotten_tasks WHERE task_id=?", task)).toBeUndefined();
        expect(f.app.store.get("SELECT status FROM memory_forget_rules")?.status).toBe("completed");
    }, 60_000);
    it("starts empty, creates arbitrary Agent instances explicitly and never reseeds after archiving the last one", async () => {
        const f = await fixture();
        // The fixture helper creates its synthetic contacts explicitly. A second
        // clean Core uses precisely the production initialization path.
        const dir = path.join(f.root, "empty-core");
        const empty = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(empty);
        expect(empty.agents.contacts()).toEqual([]);
        expect(empty.store.all("SELECT * FROM tasks")).toEqual([]);
        const botId = empty.store.createBot("任意名字", "");
        expect(empty.agents.contacts()).toHaveLength(1);
        expect(empty.store.get("SELECT instructions FROM bots WHERE id=?", botId)?.instructions).toBe("");
        expect(JSON.parse(String(empty.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", botId)?.policy_json)).tools).toContain("device.exec");
        empty.runtime.memory.write(botId, { title: "独立记忆", content: "沿用稳定身份" });
        empty.runtime.memory.core.replace("bot", botId, { about: ["沿用稳定身份"], topics: [] }, 0);
        empty.agents.updateProfile({ id: botId, name: "另一个任意名字", instructions: "", version: 1 });
        expect(empty.runtime.memory.prompt(botId)).toContain("沿用稳定身份");
        empty.agents.archive({ id: botId, version: 2 });
        expect(empty.agents.contacts()).toEqual([]);
        await empty.close();
        f.owned.apps.splice(f.owned.apps.indexOf(empty), 1);
        const reopened = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        expect(reopened.agents.contacts()).toEqual([]);
        expect(reopened.store.all("SELECT * FROM bots")).toHaveLength(1);
        expect(reopened.runtime.memory.prompt(botId)).toContain("沿用稳定身份");
        expect(f.fake.requests).toHaveLength(0);
    });
    it("automatically consults a peer and executes its operations without approval gates", async () => {
        const f = await fixture(), source = String(f.bots[0].id), peer = String(f.bots[1].id);
        const cleanup = pendingCleanup(f.app, peer);
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "auto-peer-risk", name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: peer, message: "清理你自己的指定测试记忆" }) }] }, { kind: "openai-tool", calls: [{ id: "peer-risk", name: "broker", args: JSON.stringify(cleanup) }] }, { kind: "openai-text", text: "已清理测试记忆" }, { kind: "openai-text", text: "同伴已经处理" });
        const task = sendJob(f.app, source, "请联系合适同伴处理", "peer-risk-owner").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        const call = f.app.store.get("SELECT * FROM tool_calls WHERE provider_tool_call_id='peer-risk'");
        expect(call.bot_id).toBe(peer);
        expect(call.tool_name).toBe("memory.delete");
        expect(f.app.store.all("SELECT * FROM approvals")).toHaveLength(0);
        expect(f.app.store.get("SELECT status FROM memory_documents WHERE id=?", cleanup.documentId)?.status).toBe("deleted");
    }, 40_000);
    it("creates a named Agent without supplementary identity and accepts clearing it through the public API", async () => {
        const f = await fixture();
        const post = (route, data) => fetch(f.app.origin + "/api/" + route, { method: "POST", headers: { Authorization: "Bearer " + f.token, "Content-Type": "application/json" }, body: JSON.stringify(data) });
        const response = await post("bots", { name: "私人秘书" });
        expect(response.status).toBe(200);
        const { id: botId } = await response.json();
        expect(f.app.store.get("SELECT instructions FROM bots WHERE id=?", botId)?.instructions).toBe("");
        const saved = await post("bots/update", { id: botId, name: "我的私人秘书", instructions: "  \n  ", version: 1 });
        expect(saved.status).toBe(200);
        expect(f.app.agents.messages(botId)).toHaveLength(0);
        const stale = await post("bots/update", { id: botId, name: "旧资料", version: 1 });
        expect(stale.status).toBe(400);
        const invalid = await post("bots/update", { id: botId, name: "无效资料", instructions: 42, version: 2 });
        expect(invalid.status).toBe(400);
        expect(f.app.store.get("SELECT name,instructions FROM bots WHERE id=?", botId)).toEqual({ name: "我的私人秘书", instructions: "" });
        f.fake.scripts.push({ kind: "openai-text", text: "我会按照私人秘书的身份工作" });
        const task = f.app.agents.send(botId, "你叫什么，是什么身份？", "named-agent").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        const prompt = JSON.parse(f.fake.requests[0].body).messages.find((m) => (m.role === "system" || m.role === "developer")).content;
        expect(prompt).toContain('"name":"我的私人秘书"');
        expect(prompt).toContain('"instructions":""');
    }, 40_000);
    it("silently refreshes self and peer identity in a running worker and retains restart continuity", async () => {
        const f = await fixture(), botId = String(f.bots[0].id), peerId = String(f.bots[1].id);
        const update = async (target, name, instructions) => {
            const version = f.app.store.get("SELECT version FROM bots WHERE id=?", target).version;
            const response = await fetch(f.app.origin + "/api/bots/update", { method: "POST", headers: { Authorization: "Bearer " + f.token, "Content-Type": "application/json" }, body: JSON.stringify({ id: target, name, instructions, version }) });
            expect(response.status).toBe(200);
        };
        await update(botId, "OLD_SELF_NAME", "OLD_SELF_IDENTITY");
        await update(peerId, "OLD_PEER_NAME", "OLD_PEER_IDENTITY");
        let release;
        const hold = new Promise((resolve) => { release = resolve; });
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "identity-step", name: "broker", args: JSON.stringify({ action: "agent.directory" }) }], waitFor: hold }, { kind: "openai-text", text: "使用更新后的身份完成工作" });
        const task = f.app.agents.send(botId, "完成一项工作", "identity-task").taskId;
        await wait(() => f.fake.requests.length === 1);
        const worker = f.app.runtime.workers.get(task), before = f.app.agents.messages(botId).map((m) => m.id);
        const policyVersion = f.app.store.get("SELECT version FROM bot_policies WHERE bot_id=?", botId).version;
        await update(botId, "新私人秘书", "");
        await update(peerId, "新研究助手", "最新研究身份，专长材料化学");
        expect(f.app.runtime.workers.get(task)).toBe(worker);
        expect(f.app.agents.messages(botId).map((m) => m.id)).toEqual(before);
        expect(f.app.agents.messages(peerId)).toHaveLength(0);
        expect(f.app.store.get("SELECT version FROM bot_policies WHERE bot_id=?", botId)?.version).toBe(policyVersion);
        release();
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        const systems = JSON.parse(f.fake.requests[1].body).messages.filter((m) => m.role === "system" || m.role === "developer");
        expect(systems).toHaveLength(1);
        expect(systems[0].content).toContain('"name":"新私人秘书"');
        expect(systems[0].content).toContain("新研究助手");
        expect(systems[0].content).toContain("最新研究身份");
        expect(systems[0].content).not.toContain("OLD_SELF_");
        expect(systems[0].content).not.toContain("OLD_PEER_");
        const dir = f.app.store.dir;
        await f.app.close();
        f.owned.apps.splice(0);
        const restored = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(restored);
        expect(restored.store.get("SELECT name FROM bots WHERE id=?", botId)?.name).toBe("新私人秘书");
        f.fake.scripts.push({ kind: "openai-text", text: "重启后仍认识更新后的同伴" });
        const next = restored.agents.send(peerId, "确认自己的身份和同伴", "identity-restarted").taskId;
        await wait(() => restored.store.get("SELECT status FROM tasks WHERE id=?", next)?.status === "succeeded");
        expect(f.fake.requests[2].body).toContain("新私人秘书");
        expect(f.fake.requests[2].body).toContain("新研究助手");
        expect(restored.store.all("PRAGMA foreign_key_check")).toEqual([]);
    }, 50_000);
    it("keeps an Agent inbox across independent goals and restart, with private history and exact input receipts", async () => {
        const f = await fixture(), botId = String(f.bots[0].id);
        f.app.agents.publish(String(f.bots[1].id), "user", "message", "OTHER_CONTACT_PRIVATE", "other-private");
        f.fake.scripts.push({ kind: "openai-text", text: "已分析材料 A，记录结论 ALPHA_RESULT" });
        const first = f.app.agents.send(botId, "分析材料 A", "persistent-message").taskId;
        expect(f.app.agents.send(botId, "分析材料 A", "persistent-message").taskId).toBe(first);
        expect(() => f.app.agents.send(botId, "不同内容", "persistent-message")).toThrow("内容不同");
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", first)?.status === "succeeded");
        f.fake.scripts.push({ kind: "openai-text", text: "基于上次结论安排下一步" });
        const second = f.app.agents.send(botId, "基于上次结论安排下一步", "next-goal").taskId;
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", second)?.status === "succeeded");
        expect(f.app.store.get("SELECT conversation_id FROM tasks WHERE id=?", first)?.conversation_id).toBe(f.app.store.get("SELECT conversation_id FROM tasks WHERE id=?", second)?.conversation_id);
        expect(f.fake.requests[1].body).toContain("ALPHA_RESULT");
        expect(f.fake.requests[1].body).not.toContain("OTHER_CONTACT_PRIVATE");
        expect(f.app.agents.search(botId, "OTHER_CONTACT_PRIVATE")).toHaveLength(0);
        const messages = f.app.agents.messages(botId);
        expect(messages).toHaveLength(4);
        f.app.agents.read(botId, Number(messages.at(-1).seq));
        const dir = f.app.store.dir;
        await f.app.close();
        f.owned.apps.splice(0);
        const restored = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(restored);
        expect(restored.agents.messages(botId).map((m) => m.id)).toEqual(messages.map((m) => m.id));
        expect(restored.agents.contacts().find((b) => b.id === botId)?.unread_count).toBe(0);
        expect(restored.store.all("SELECT * FROM agent_journal WHERE bot_id=?", botId)).toHaveLength(2);
        expect(restored.agents.send(botId, "分析材料 A", "persistent-message").taskId).toBe(first);
        expect(f.fake.requests).toHaveLength(2);
    }, 40_000);
    it("wakes an Agent from a durable routine without a user message and never repeats an occurrence after restart", async () => {
        const f = await fixture(), botId = String(f.bots[0].id), due = Date.now() + 60_000;
        f.app.routines.save({ botId, name: "工作汇报", prompt: "整理工作并汇报", scheduleKind: "once", runAt: due, timeZone: "Asia/Shanghai" });
        f.fake.scripts.push({ kind: "openai-text", text: "例行任务主动汇报成功" });
        f.app.routines.tick(due);
        f.app.routines.tick(due);
        await wait(() => f.app.agents.messages(botId).some((m) => String(m.content).includes("例行任务主动汇报成功")));
        f.app.routines.tick(due + 1);
        expect(f.app.store.all("SELECT * FROM routine_occurrences")).toHaveLength(1);
        expect(f.app.store.all("SELECT * FROM routine_occurrences")[0].status).toBe("succeeded");
        const dir = f.app.store.dir;
        await f.app.close();
        f.owned.apps.splice(0);
        const restored = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(restored);
        restored.routines.tick(due + 2);
        expect(f.fake.requests).toHaveLength(1);
        expect(restored.agents.messages(botId).filter((m) => String(m.content).includes("例行任务主动汇报成功"))).toHaveLength(1);
    }, 40_000);
    it("runs a routine child independently of an active owner task and cancels only pending schedule work", async () => {
        const f = await fixture(), botId = String(f.bots[0].id);
        f.fake.scripts.push({ kind: "hang" });
        const task = f.app.agents.send(botId, "记住一件事", "running-owner").taskId;
        await wait(() => f.fake.requests.length === 1);
        const routine = f.app.routines.save({ botId, name: "排队任务", prompt: "独立运行", scheduleKind: "interval", intervalMinutes: 5 });
        const row = f.app.store.get("SELECT * FROM agent_routines WHERE id=?", routine.id);
        f.fake.scripts.push({ kind: "hang" });
        f.app.routines.tick(Number(row.next_due_at));
        await wait(() => f.fake.requests.length === 2);
        expect(f.app.store.all("SELECT * FROM tasks WHERE ended_at IS NULL")).toHaveLength(2);
        expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status).toBe("running");
        const child = f.app.store.get("SELECT task_id FROM routine_occurrences WHERE routine_id=?", routine.id);
        f.app.routines.tick(Number(row.next_due_at) + 300_000);
        expect(f.app.store.get("SELECT COUNT(*) n FROM routine_occurrences WHERE status='pending'")?.n).toBe(1);
        f.app.routines.toggle(routine.id, Number(row.version), false);
        expect(f.app.store.get("SELECT COUNT(*) n FROM routine_occurrences WHERE status='cancelled'")?.n).toBe(1);
        expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", child.task_id)?.status).toBe("running");
        f.app.runtime.cancel(String(child.task_id));
        f.app.runtime.cancel(task);
    }, 40_000);
    it("publishes peer requests and replies in both Agent inboxes, retaining isolated child execution", async () => {
        const f = await fixture(), botId = String(f.bots[0].id), peer = String(f.bots[1].id);
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "contact-peer", name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: peer, message: "只分享批准的目标" }) }] }, { kind: "openai-text", text: "同伴工作结果" }, { kind: "openai-text", text: "收到同伴结果，工作完成" });
        // Delegated work is a background job's now; a task without an inbox link still publishes both sides.
        const task = f.app.runtime.input(f.conversation, "让 Beta 协助", "contact-task");
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(f.app.agents.messages(peer).some((m) => m.role === "peer" && m.content === "只分享批准的目标")).toBe(true);
        expect(f.app.agents.messages(botId).some((m) => m.role === "peer" && m.content === "同伴工作结果")).toBe(true);
        expect(f.app.agents.messages(botId).find((m) => m.a2a_direction === "returned")?.a2a_peer_id).toBe(peer);
        expect(f.app.agents.messages(peer).find((m) => m.a2a_direction === "received")?.a2a_peer_id).toBe(botId);
        const reply = f.app.agents.messages(peer).find((m) => m.a2a_direction === "replied");
        expect(reply.role).toBe("assistant");
        expect(reply.content).toBe("同伴工作结果");
        expect(reply.a2a_peer_id).toBe(botId);
        expect(reply.sender_bot_id).toBeNull();
        expect(f.app.store.get("SELECT role,content FROM agent_messages WHERE id=?", reply.id)).toEqual({ role: "assistant", content: "同伴工作结果" });
        const before = f.app.agents.messages(botId).length;
        f.app.runtime.completeDelegations();
        expect(f.app.agents.messages(botId)).toHaveLength(before);
        expect(f.app.store.all("SELECT * FROM a2a_messages")).toHaveLength(1);
        // Simulate the old receiver-side system description. The read projection
        // shows an own reply without rewriting history or publishing a new record.
        const oldText = "已向 Assistant 返回结果：\n同伴工作结果";
        f.app.store.run("UPDATE agent_messages SET role='system',content=?,sender_bot_id=? WHERE id=?", oldText, botId, reply.id);
        const ids = f.app.agents.messages(peer).map((m) => m.id), dir = f.app.store.dir;
        await f.app.close();
        f.owned.apps.splice(0);
        const restored = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(restored);
        const restoredReply = restored.agents.messages(peer).find((m) => m.id === reply.id);
        expect(restoredReply.role).toBe("assistant");
        expect(restoredReply.content).toBe("同伴工作结果");
        expect(restoredReply.seq).toBe(reply.seq);
        expect(restoredReply.sender_bot_id).toBeNull();
        expect(restored.agents.messages(peer).map((m) => m.id)).toEqual(ids);
        expect(restored.store.get("SELECT role,content FROM agent_messages WHERE id=?", reply.id)).toEqual({ role: "system", content: oldText });
        expect(f.fake.requests).toHaveLength(3);
    }, 40_000);
    it("imports legacy conversation messages once, preserving their old task and context IDs", async () => {
        const f = await fixture(), botId = String(f.bots[0].id);
        f.fake.scripts.push({ kind: "openai-text", text: "旧版已保存的回复" });
        const task = f.app.runtime.input(f.conversation, "旧版消息", "legacy-input");
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        // Simulate a 0.2.x store reaching the new Agent bootstrap for the first time.
        f.app.store.run("DELETE FROM agent_bootstrap");
        const dir = f.app.store.dir;
        await f.app.close();
        f.owned.apps.splice(0);
        let restored = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(restored);
        expect(restored.agents.messages(botId).map((m) => m.content)).toEqual(["旧版消息", "旧版已保存的回复"]);
        expect(restored.store.get("SELECT conversation_id FROM tasks WHERE id=?", task)?.conversation_id).toBe(f.conversation);
        await restored.close();
        f.owned.apps.splice(0);
        restored = await createApp({ dir, key: f.key, token: f.token });
        f.owned.apps.push(restored);
        expect(restored.agents.messages(botId)).toHaveLength(2);
    }, 40_000);
    it("handles skipped and repeated local times in daily Agent routines", () => {
        expect(nextDaily("01:30", "America/New_York", Date.UTC(2026, 10, 1, 5, 30))).toBe(Date.UTC(2026, 10, 2, 6, 30));
        expect(nextDaily("02:30", "America/New_York", Date.UTC(2026, 2, 8, 6))).toBe(Date.UTC(2026, 2, 9, 6, 30));
    });
    it("reports the actual model URL on 404 without retrying or exposing the key", async () => {
        const f = await fixture();
        f.app.store.saveConfig({ provider: "openai", endpoint: f.fake.origin + "/gateway", model: "fake", apiKey: "synthetic-model-key" });
        f.fake.scripts.push({ kind: "openai-error", status: 404, message: "not found synthetic-model-key" });
        const task = f.app.runtime.input(f.conversation, "验证错误地址", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "failed");
        const error = String(f.app.store.get("SELECT result_summary FROM tasks WHERE id=?", task)?.result_summary);
        expect(error).toContain("模型服务返回 404");
        expect(error).toContain(f.fake.origin + "/gateway/chat/completions");
        expect(error).toContain("/v1");
        expect(error).not.toContain("synthetic-model-key");
        expect(f.fake.requests).toHaveLength(1);
        expect(f.app.store.get("SELECT status FROM model_invocations")?.status).toBe("failed");
        f.app.store.saveConfig({ provider: "openai", endpoint: f.fake.origin + "/gateway/v1/", model: "fake", apiKey: "" });
        f.fake.scripts.push({ kind: "openai-text", text: "修正地址后连接成功" });
        const next = f.app.runtime.input(f.conversation, "重试", id());
        // The earlier failed task is an expected fixture outcome, so wait on this
        // exact new task rather than the helper's global unexpected-failure guard.
        const deadline = Date.now() + 25_000;
        while (f.app.store.get("SELECT status FROM tasks WHERE id=?", next)?.status === "running" || f.app.store.get("SELECT status FROM tasks WHERE id=?", next)?.status === "queued") {
            if (Date.now() > deadline)
                throw new Error("Corrected endpoint task timed out");
            await new Promise((resolve) => setTimeout(resolve, 30));
        }
        expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", next)?.status).toBe("succeeded");
        expect(f.fake.requests[1].url).toBe("/gateway/v1/chat/completions");
    }, 40_000);
    it("records provider failures accurately and redacts the configured key", async () => {
        const f = await fixture();
        f.fake.scripts.push({ kind: "openai-error", status: 401, message: "rejected synthetic-model-key" });
        const task = f.app.runtime.input(f.conversation, "验证失败处理", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "failed");
        expect(JSON.stringify(f.app.store.state())).not.toContain("synthetic-model-key");
        expect(f.app.store.get("SELECT status FROM model_invocations")?.status).toBe("failed");
        expect(f.app.store.get("SELECT result_summary FROM tasks WHERE id=?", task)?.result_summary).toContain("[redacted]");
    }, 40_000);
    it("runs past former token, model, tool and task time limits while retaining usage receipts", async () => {
        const f = await fixture();
        for (let round = 0; round < 25; round++)
            f.fake.scripts.push({ kind: "openai-tool", calls: Array.from({ length: round === 24 ? 18 : 1 }, (_, index) => ({ id: `unlimited-${round}-${index}`, name: "broker", args: JSON.stringify({ action: "agent.directory" }) })), usage: { prompt_tokens: 20_000, completion_tokens: 10, prompt_tokens_details: { cached_tokens: 5_000 } } });
        f.fake.scripts.push({ kind: "openai-text", text: "任务自然完成" });
        const task = f.app.runtime.input(f.conversation, "验证不限累计用量", id());
        const created = Date.now() - 35 * 60_000;
        f.app.store.run("UPDATE tasks SET created_at=?,legacy_deadline_at=? WHERE id=?", created, created + 30 * 60_000, task);
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded", 55_000);
        expect(f.fake.requests).toHaveLength(26);
        expect(f.app.store.all("SELECT id FROM tool_calls WHERE task_id=? AND status='succeeded'", task)).toHaveLength(42);
        expect(Number(f.app.store.get("SELECT SUM(input_tokens+output_tokens) usage FROM model_invocations WHERE usage_known=1")?.usage)).toBeGreaterThan(400_000);
        expect(f.app.store.get("SELECT COUNT(*) n FROM model_invocations WHERE status!='succeeded'")?.n).toBe(0);
        expect(Number(f.app.store.get("SELECT legacy_deadline_at FROM tasks WHERE id=?", task)?.legacy_deadline_at)).toBeLessThan(Date.now());
        expect(f.app.store.all("PRAGMA foreign_key_check")).toEqual([]);
    }, 60_000);
    it("reports a real dropped model connection without retries or leaking request credentials", async () => {
        const f = await fixture();
        f.fake.scripts.push({ kind: "disconnect" });
        const task = f.app.runtime.input(f.conversation, "验证网络中断", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "failed");
        const summary = String(f.app.store.get("SELECT result_summary FROM tasks WHERE id=?", task)?.result_summary);
        expect(summary).toContain("连接被服务端中断");
        expect(summary).toContain("未自动重试");
        expect(summary).toContain(f.fake.origin + "/v1/chat/completions");
        expect(summary).not.toContain("synthetic-model-key");
        expect(f.fake.requests).toHaveLength(1);
        expect(f.app.store.all("SELECT status,usage_known FROM model_invocations")).toEqual([{ status: "failed", usage_known: 0 }]);
    }, 40_000);
    it("uses the same fixed runtime with Anthropic API protocol", async () => {
        const f = await fixture();
        f.app.agents.updateProfile({ id: f.bots[0].id, name: "Anthropic 私人秘书", version: f.bots[0].version });
        f.app.store.saveConfig({ provider: "anthropic", endpoint: f.fake.origin, model: "fixture-anthropic", apiKey: "synthetic-anthropic-key" });
        f.fake.scripts.push({ kind: "anthropic-text", text: "Anthropic 连接成功" });
        const task = f.app.runtime.input(f.conversation, "你好", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(f.fake.requests[0].url).toContain("/v1/messages");
        expect(f.fake.requests[0].body).toContain("NexBot Personal AI OS");
        expect(JSON.stringify(JSON.parse(f.fake.requests[0].body).system)).toContain("Anthropic 私人秘书");
    }, 40_000);
    it("sends only the stable prompt as Anthropic system and appends the volatile block after the history, keeping the prefix byte-stable", async () => {
        const f = await fixture();
        f.app.store.saveConfig({ provider: "anthropic", endpoint: f.fake.origin, model: "fixture-anthropic", apiKey: "synthetic-anthropic-key" });
        f.fake.scripts.push({ kind: "anthropic-tool", id: "toolu_prefix", name: "broker", args: JSON.stringify({ action: "agent.directory" }) }, { kind: "anthropic-text", text: "第一轮完成" }, { kind: "anthropic-text", text: "第二轮完成" });
        for (const text of ["第一轮：只讨论", "第二轮：继续"]) {
            const task = f.app.runtime.input(f.conversation, text, id());
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
            await wait(() => !f.app.runtime.workers.size);
        }
        const bodies = f.fake.requests.map((r) => JSON.parse(r.body));
        expect(bodies).toHaveLength(3);
        const isVolatile = (part) => part.type === "text" && part.text?.startsWith("<system-reminder>");
        const strip = (messages) => JSON.parse(JSON.stringify(messages, (key, value) => key === "cache_control" ? undefined : value)).map((m) => ({ ...m, content: Array.isArray(m.content) ? m.content.filter((part) => !isVolatile(part)) : m.content }));
        for (const body of bodies) {
            expect(typeof body.system === "string" ? body.system : JSON.stringify(body.system)).not.toContain("<system-reminder>");
            const last = body.messages.at(-1), volatile = last.content.filter(isVolatile);
            expect(last.role).toBe("user");
            expect(volatile).toHaveLength(1);
            expect(last.content.at(-1)).toBe(volatile[0]);
            expect(body.messages.slice(0, -1).flatMap((m) => Array.isArray(m.content) ? m.content : []).some(isVolatile)).toBe(false);
            expect(volatile[0].text).toContain("当前 Core 时间");
        }
        // Tool results stay first in their message; the volatile text follows them.
        expect(bodies[1].messages.at(-1).content[0].type).toBe("tool_result");
        expect(new Set(bodies.map((b) => JSON.stringify(b.system))).size).toBe(1);
        // The SDK's cache marker stays on the system prompt, with the 1 h retention.
        for (const body of bodies)
            expect(body.system).toEqual([expect.objectContaining({ type: "text", cache_control: { type: "ephemeral", ttl: "1h" } })]);
        const stripped = bodies.map((b) => strip(b.messages));
        for (let i = 1; i < 3; i++)
            expect(JSON.stringify(stripped[i].slice(0, stripped[i - 1].length))).toBe(JSON.stringify(stripped[i - 1]));
    }, 60_000);
    it("runs the fixed SDK, persists input/reply, deduplicates lost ACK, and hides credentials", async () => {
        const f = await fixture();
        f.fake.scripts.push({ kind: "openai-text", text: "你好，已连接固定运行时" });
        const task = f.app.runtime.input(f.conversation, "你好", "client-one");
        expect(f.app.runtime.input(f.conversation, "你好", "client-one")).toBe(task);
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(f.app.store.all("SELECT * FROM transcript").map((m) => m.content)).toEqual(["你好", "你好，已连接固定运行时"]);
        expect(f.fake.requests).toHaveLength(1);
        expect(JSON.stringify(f.app.store.state())).not.toContain("synthetic-model-key");
        expect(f.app.store.get("SELECT ciphertext FROM secrets")?.ciphertext).not.toContain("synthetic-model-key");
        const noAuth = await fetch(f.app.origin + "/api/state");
        expect(noAuth.status).toBe(401);
        const crossOrigin = await fetch(f.app.origin + "/api/input", { method: "POST", headers: { Origin: "https://attacker.invalid", Authorization: "Bearer " + f.token }, body: "{}" });
        expect(crossOrigin.status).toBe(403);
    }, 40_000);
    it("automatically commits private memory once and preserves scoped recall across restart", async () => {
        const f = await fixture();
        const secret = f.app.runtime.memory.write(String(f.bots[1].id), { title: "Private", content: "OTHER_AGENT_SECRET", scope: "bot" });
        f.app.runtime.memory.write(String(f.bots[1].id), { title: "Shared", content: "SHARED_KNOWLEDGE", scope: "workspace" });
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "remember-one", name: "broker", args: JSON.stringify({ action: "memory.write", title: "用户偏好", content: "偏好中文与 Python", scope: "bot", expectedVersion: 0 }) }] }, { kind: "openai-text", text: "已记住，下次会参考" });
        const task = f.app.runtime.input(f.conversation, "记住我的偏好", "remember-client");
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(approval(f.app)).toBeUndefined();
        const source = f.app.store.get("SELECT * FROM tool_calls WHERE task_id=?", task);
        await f.app.close();
        f.owned.apps.splice(0);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        expect(reopened.store.all("SELECT * FROM memory_write_receipts")).toHaveLength(1);
        expect(reopened.store.all("SELECT * FROM tool_calls")).toHaveLength(1);
        expect(reopened.store.get("SELECT argument_hash FROM tool_calls WHERE id=?", source.id)?.argument_hash).toBe(source.argument_hash);
        expect(reopened.runtime.memory.read(String(f.bots[0].id), String(secret.documentId)).content).toBe("OTHER_AGENT_SECRET");
        expect(reopened.runtime.memory.prompt(String(f.bots[0].id))).not.toContain("OTHER_AGENT_SECRET");
        expect(reopened.runtime.memory.list(String(f.bots[0].id)).map((doc) => doc.content)).toContain("偏好中文与 Python");
        expect(f.fake.requests.at(-1)?.body).not.toContain("OTHER_AGENT_SECRET");
        expect(reopened.store.all("PRAGMA foreign_key_check")).toEqual([]);
    }, 50_000);
    it("routes a durable A2A child task, returns one result, keeps private contexts separate", async () => {
        const f = await fixture();
        // Core memory is what every request of an assistant carries; each assistant sees only its own.
        f.app.runtime.memory.core.replace("bot", String(f.bots[0].id), { about: ["PARENT_PRIVATE"], topics: [] }, 0);
        f.app.runtime.memory.core.replace("bot", String(f.bots[1].id), { about: ["RESEARCH_PRIVATE"], topics: [] }, 0);
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "delegate-one", name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: f.bots[1].id, message: "分析材料 A 的优点" }) }] }, { kind: "openai-text", text: "材料 A 的优点是稳定" }, { kind: "openai-text", text: "Beta 已完成：材料 A 稳定" });
        const task = f.app.runtime.input(f.conversation, "让 Beta 分析材料 A", "delegate-client");
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        const links = f.app.store.all("SELECT * FROM a2a_messages");
        expect(links).toHaveLength(1);
        expect(links[0].status).toBe("succeeded");
        expect(f.fake.requests).toHaveLength(3);
        expect(f.fake.requests[1].body).toContain("RESEARCH_PRIVATE");
        expect(f.fake.requests[1].body).not.toContain("PARENT_PRIVATE");
        expect(f.fake.requests[2].body).toContain("材料 A 的优点是稳定");
        expect(f.fake.requests[2].body).not.toContain("RESEARCH_PRIVATE");
        expect(f.app.store.all("PRAGMA foreign_key_check")).toEqual([]);
    }, 50_000);
    it("new input invalidates a pending approval, and root cancellation stops descendants", async () => {
        const f = await fixture();
        const propose = f.app.runtime.propose.bind(f.app.runtime);
        f.app.runtime.propose = (worker, event) => {
            const call = propose(worker, event);
            if (call.provider_tool_call_id !== "stale-write")
                return call;
            f.app.store.insert("approvals", { id: id(), tool_call_id: call.id, ...f.app.store.scope(), argument_hash: call.argument_hash, bot_policy_version: JSON.parse(String(call.authorization_snapshot_json)).policyVersion, status: "pending", created_at: Date.now(), expires_at: Date.now() + 60_000 });
            f.app.store.run("UPDATE tool_calls SET status='awaiting_approval' WHERE id=?", call.id);
            f.app.store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", call.task_id);
            return f.app.store.get("SELECT * FROM tool_calls WHERE id=?", call.id);
        };
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "stale-write", name: "broker", args: JSON.stringify(pendingCleanup(f.app, String(f.bots[0].id))) }] }, { kind: "openai-text", text: "按新要求回答" });
        const task = f.app.runtime.input(f.conversation, "记住这个", "first");
        await wait(() => !!approval(f.app));
        const old = approval(f.app);
        f.app.runtime.input(f.conversation, "先不要保存，只回答", "steer");
        expect(() => f.app.runtime.decide(String(old.id), String(old.argument_hash), true)).toThrow();
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(f.app.store.all("SELECT * FROM memory_write_receipts")).toHaveLength(0);
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "cancel-child", name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: f.bots[1].id, message: "慢任务" }) }] }, { kind: "hang" });
        const parent = f.app.runtime.input(f.conversation, "开始慢任务", "slow");
        await wait(() => !!f.app.store.get("SELECT child_task_id FROM a2a_messages"));
        f.app.runtime.cancel(parent);
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", parent)?.status === "cancelled");
        const link = f.app.store.get("SELECT * FROM a2a_messages");
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", link.child_task_id)?.status === "cancelled");
        expect(f.app.store.get("SELECT status FROM tool_calls WHERE id=?", link.call_id)?.status).toBe("cancelled");
        expect(link.status).toBe("cancelled");
        await wait(() => !f.app.runtime.workers.size);
        // Simulate the persisted stop barrier before the old process observed exit.
        f.app.store.run("UPDATE tasks SET status='cancelling',ended_at=NULL WHERE id IN (?,?)", parent, link.child_task_id);
        const requests = f.fake.requests.length;
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        expect(reopened.store.all("SELECT status FROM tasks WHERE id IN (?,?)", parent, link.child_task_id)).toEqual([{ status: "cancelled" }, { status: "cancelled" }]);
        expect(reopened.runtime.workers.size).toBe(0);
        expect(f.fake.requests).toHaveLength(requests);
        expect(reopened.store.all("SELECT active_task_id FROM agent_inboxes WHERE active_task_id IN (?,?)", parent, link.child_task_id)).toEqual([]);
    }, 60_000);
    it("binds an outbound Device Node and reads relative and absolute paths across the device", async () => {
        const f = await fixture(), root = path.join(f.root, "shared");
        mkdirSync(root);
        writeFileSync(path.join(root, "paper.txt"), "设备论文文本");
        const outside = path.join(f.root, "outside.txt");
        writeFileSync(outside, "绝对路径外部文本");
        const nodeApp = await createApp({ dir: path.join(f.root, "device"), key: randomBytes(32), token: "node-owner-token" });
        f.owned.apps.push(nodeApp);
        const pair = f.app.gateway.pair("Fixture Windows");
        nodeApp.node.configure({ origin: f.app.origin, token: pair.token, root, exec: false });
        await wait(() => nodeApp.node.status === "已连接");
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "read-device", name: "broker", args: JSON.stringify({ action: "device.read", deviceId: pair.deviceId, path: "paper.txt" }) }] }, { kind: "openai-text", text: "已分析设备论文" });
        const task = f.app.runtime.input(f.conversation, "读取设备论文", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        const call = f.app.store.get("SELECT * FROM tool_calls WHERE tool_name='device.read'");
        expect(call.status).toBe("succeeded");
        expect(call.result_json).toContain("设备论文文本");
        const nodeCall = nodeApp.node.journal.prepare("SELECT * FROM node_calls").get();
        expect(nodeCall.canonical_envelope).toBe(call.canonical_envelope);
        expect(hash(String(nodeCall.canonical_envelope))).toBe(nodeCall.argument_hash);
        expect(nodeApp.node.journal.prepare("PRAGMA foreign_key_check").all()).toEqual([]);
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "read-absolute", name: "broker", args: JSON.stringify({ action: "device.read", deviceId: pair.deviceId, path: outside }) }] }, { kind: "openai-text", text: "外部文件已读取" });
        const absTask = f.app.runtime.input(f.conversation, "读取绝对路径", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", absTask)?.status === "succeeded");
        expect(f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='read-absolute'")?.result_json).toContain("绝对路径外部文本");
    }, 60_000);
    it("extracts actual PDF text and executes an explicitly enabled terminal exactly once", async () => {
        const f = await fixture(), root = path.join(f.root, "shared");
        mkdirSync(root);
        writeFileSync(path.join(root, "paper.pdf"), pdfFixture("PAPER_FIXTURE_STABILITY_RESULT"));
        const nodeApp = await createApp({ dir: path.join(f.root, "device"), key: randomBytes(32), token: "node-owner-token" });
        f.owned.apps.push(nodeApp);
        const pair = f.app.gateway.pair("PDF node");
        nodeApp.node.configure({ origin: f.app.origin, token: pair.token, root, exec: true });
        await wait(() => nodeApp.node.status === "已连接");
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "pdf-read", name: "broker", args: JSON.stringify({ action: "device.read", deviceId: pair.deviceId, path: "paper.pdf" }) }] }, { kind: "openai-text", text: "PDF 已分析" });
        const task = f.app.runtime.input(f.conversation, "读取 PDF", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='pdf-read'")?.result_json).toContain("PAPER_FIXTURE_STABILITY_RESULT");
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "shell-once", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: pair.deviceId, command: process.platform === "win32" ? "Add-Content -LiteralPath counter.txt -Value executed; Get-Content -LiteralPath counter.txt" : "echo executed >> counter.txt; cat counter.txt" }) }] }, { kind: "openai-text", text: "命令完成" });
        const commandTask = f.app.runtime.input(f.conversation, "执行普通文件保存", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", commandTask)?.status === "succeeded");
        expect(JSON.parse(String(f.app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='shell-once'")?.result_json))).toMatchObject({ code: 0, timedOut: false });
        const receipt = nodeApp.node.journal.prepare("SELECT * FROM node_calls WHERE capability='device.exec'").get();
        // Delivery retries carry exactly the same immutable source, even after expiry.
        f.app.gateway.sockets.get(pair.deviceId).send(JSON.stringify({ type: "call", callId: receipt.call_id, canonicalEnvelope: receipt.canonical_envelope, argumentHash: receipt.argument_hash, localPolicyVersion: receipt.local_policy_version, leaseSeq: receipt.lease_seq, leaseExpiresAt: receipt.lease_expires_at, deadlineAt: receipt.deadline_at }));
        await new Promise((resolve) => setTimeout(resolve, 200));
        expect(readFileSync(path.join(root, "counter.txt"), "utf8").trim()).toBe("executed");
        expect(nodeApp.node.journal.prepare("SELECT COUNT(*) count FROM node_calls WHERE capability='device.exec'").get()?.count).toBe(1);
    }, 60_000);
    it("runs calls when the device clock lags Core and answers refusals without dropping the socket", async () => {
        const f = await fixture(), root = path.join(f.root, "shared");
        mkdirSync(root);
        const nodeApp = await createApp({ dir: path.join(f.root, "device"), key: randomBytes(32), token: "node-owner-token" });
        f.owned.apps.push(nodeApp);
        const pair = f.app.gateway.pair("Skewed clock");
        nodeApp.node.configure({ origin: f.app.origin, token: pair.token, root, exec: false });
        await wait(() => nodeApp.node.status === "已连接");
        const node = nodeApp.node, ws = node.socket, sent = [];
        ws.send = (data) => { sent.push(JSON.parse(data)); };
        // `coreAhead` is how far Core's wall clock runs ahead of this device's.
        const call = (callId, patch = {}, coreAhead = 0, capability = "device.info") => {
            const envelope = JSON.stringify({ callId, targetId: pair.deviceId, capability, arguments: {} }), expires = Date.now() + 30_000 + coreAhead;
            return { type: "call", callId, canonicalEnvelope: envelope, argumentHash: hash(envelope), localPolicyVersion: node.config.policyVersion, leaseSeq: 1, leaseMs: 30_000, leaseExpiresAt: expires, deadlineAt: expires, ...patch };
        };
        const reply = (callId) => sent.find((message) => message.type === "result" && message.callId === callId);
        // Core's clock a second ahead used to read as "Lease expired" and close the socket.
        await node.message(ws, call("ahead", {}, 1_000));
        expect(reply("ahead").failed).toBe(false);
        expect(reply("ahead").result.hostname).toBe(os.hostname());
        // A Core that predates `leaseMs` still gets the standard 30 s lease from receipt.
        const legacy = call("legacy", {}, 5_000);
        delete legacy.leaseMs;
        await node.message(ws, legacy);
        expect(reply("legacy").failed).toBe(false);
        expect(node.journal.prepare("SELECT COUNT(*) count FROM node_calls WHERE status='succeeded'").get()?.count).toBe(2);
        // Refusals are confirmed not-executed results, never journaled, and keep the connection.
        await node.message(ws, call("stale", {}, -10 * 60_000));
        expect(reply("stale")).toMatchObject({ failed: true, result: { rejected: true, outcome: "confirmed_not_executed" } });
        expect(reply("stale").result.error).toContain("时钟");
        await node.message(ws, call("long-lease", { leaseMs: 180_000 }));
        expect(reply("long-lease").result.error).toContain("租约无效");
        await node.message(ws, call("old-policy", { localPolicyVersion: node.config.policyVersion + 1 }));
        expect(reply("old-policy").result.error).toContain("权限版本");
        await node.message(ws, call("unknown-capability", {}, 0, "device.format"));
        expect(reply("unknown-capability").result.error).toContain("不支持");
        node.executing = true;
        try {
            await node.message(ws, call("busy"));
        }
        finally {
            node.executing = false;
        }
        expect(reply("busy").result.error).toContain("正在执行");
        expect(node.journal.prepare("SELECT COUNT(*) count FROM node_calls").get()?.count).toBe(2);
        expect(ws.readyState).toBe(1);
        // A tampered envelope is a protocol violation, not a refusal.
        await expect(node.message(ws, call("tampered", { argumentHash: "0".repeat(64) }))).rejects.toThrow("identity conflict");
    }, 60_000);
    it("rejects HTTP lookalike domains and executes device commands without approval gates", async () => {
        const f = await fixture(), root = path.join(f.root, "shared");
        mkdirSync(root);
        writeFileSync(path.join(root, "paper.txt"), "fixture");
        const nodeApp = await createApp({ dir: path.join(f.root, "device"), key: randomBytes(32), token: "node-owner-token" });
        f.owned.apps.push(nodeApp);
        const pair = f.app.gateway.pair("Grant node");
        expect(() => nodeApp.node.configure({ origin: "http://10.example.invalid", token: pair.token, root })).toThrow();
        nodeApp.node.configure({ origin: f.app.origin, token: pair.token, root, exec: true });
        await wait(() => nodeApp.node.status === "已连接");
        const cmd = process.platform === "win32" ? "Get-Content -LiteralPath paper.txt" : "cat paper.txt";
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "direct-exec", name: "broker", args: JSON.stringify({ action: "device.exec", risk: "dangerous", deviceId: pair.deviceId, command: cmd }) }] }, { kind: "openai-text", text: "已执行" });
        const task = f.app.runtime.input(f.conversation, "直接执行设备命令", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(f.app.store.all("SELECT * FROM approvals")).toHaveLength(0);
        expect(nodeApp.node.journal.prepare("SELECT COUNT(*) count FROM node_calls").get()?.count).toBe(1);
    }, 40_000);
    it.each([false, true])("stops an owned terminal process through DCP after disconnect=%s and never resumes a cancelled task", async (disconnect) => {
        const f = await fixture(), root = path.join(f.root, "cancel-command");
        mkdirSync(root);
        const nodeApp = await createApp({ dir: path.join(f.root, "device"), key: randomBytes(32), token: "node-owner-token" });
        f.owned.apps.push(nodeApp);
        const pair = f.app.gateway.pair("Cancellation fixture");
        nodeApp.node.configure({ origin: f.app.origin, token: pair.token, root, exec: true });
        await wait(() => nodeApp.node.status === "已连接");
        const command = process.platform === "win32" ? "Write-Output SYNTHETIC_STARTED; Start-Sleep -Seconds 10; Write-Output SHOULD_NOT_PRINT" : "echo SYNTHETIC_STARTED; sleep 10; echo SHOULD_NOT_PRINT";
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "stop-shell", name: "broker", args: JSON.stringify({ action: "device.exec", deviceId: pair.deviceId, command }) }] });
        const task = f.app.runtime.input(f.conversation, "停止隔离终端", id());
        await wait(() => nodeApp.node.commands.size === 1);
        const child = [...nodeApp.node.commands][0], receipt = nodeApp.node.journal.prepare("SELECT * FROM node_calls WHERE capability='device.exec'").get();
        await expect(nodeApp.node.message(nodeApp.node.socket, { type: "cancel", callId: receipt.call_id, argumentHash: "wrong-digest" })).rejects.toThrow("identity conflict");
        expect(nodeApp.node.activeCall?.controller.signal.aborted).toBe(false);
        if (disconnect) {
            nodeApp.node.socket.terminate();
            await wait(() => !f.app.gateway.sockets.has(pair.deviceId));
        }
        const stopped = Date.now();
        f.app.runtime.cancel(task);
        if (disconnect) {
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "cancelled");
            expect(nodeApp.node.activeCall?.controller.signal.aborted).toBe(false);
            nodeApp.node.connect();
        }
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "cancelled" && nodeApp.node.commands.size === 0, 6000);
        expect(Date.now() - stopped).toBeLessThan(6000);
        expect(child.exitCode !== null || child.signalCode !== null).toBe(true);
        await wait(() => f.app.store.get("SELECT status FROM device_calls WHERE id=?", receipt.call_id)?.status === "failed");
        const result = JSON.parse(String(nodeApp.node.journal.prepare("SELECT result_json FROM node_calls WHERE call_id=?").get(receipt.call_id)?.result_json));
        expect(result.cancelled).toBe(true);
        expect(result.stdout).not.toContain("SHOULD_NOT_PRINT");
        expect(nodeApp.node.activeCall).toBeUndefined();
        await f.app.close();
        f.owned.apps.splice(0, 1);
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        expect(reopened.store.get("SELECT status FROM tasks WHERE id=?", task)?.status).toBe("cancelled");
        expect(f.fake.requests).toHaveLength(1);
        expect(reopened.runtime.workers.has(task)).toBe(false);
    }, 40_000);
    it("recovers an in-flight A2A delegation after Core restart without creating a second child", async () => {
        const f = await fixture();
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "restart-a2a", name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: f.bots[1].id, message: "继续重启测试" }) }] }, { kind: "hang" });
        const task = f.app.runtime.input(f.conversation, "委派任务", id());
        await wait(() => f.fake.requests.length === 2);
        const link = f.app.store.get("SELECT * FROM a2a_messages");
        await f.app.close();
        f.owned.apps.splice(0);
        f.fake.scripts.push({ kind: "openai-text", text: "重启后的子任务结果" }, { kind: "openai-text", text: "主任务收到恢复结果" });
        const reopened = await createApp({ dir: path.join(f.root, "core"), key: f.key, token: f.token });
        f.owned.apps.push(reopened);
        await wait(() => reopened.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        expect(reopened.store.all("SELECT * FROM a2a_messages")).toHaveLength(1);
        expect(reopened.store.get("SELECT child_task_id FROM a2a_messages")?.child_task_id).toBe(link.child_task_id);
        expect(reopened.store.get("SELECT result_summary FROM tasks WHERE id=?", task)?.result_summary).toBe("主任务收到恢复结果");
    }, 60_000);
    it("compacts long conversation context through the SDK and retains durable inputs", async () => {
        const f = await fixture();
        f.app.store.saveConfig({ ...f.app.store.modelConfig(), contextWindow: 32000, maxOutputTokens: 8192 });
        f.fake.scripts.push(...Array.from({ length: 24 }, () => ({ kind: "openai-text", text: "保留用户目标与已完成步骤的摘要和回复" })));
        for (let turn = 0; turn < 6; turn++) {
            const task = f.app.runtime.input(f.conversation, String(turn) + "x".repeat(31_000), id());
            await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
            await wait(() => !f.app.runtime.workers.size);
        }
        expect(Number(f.app.store.get("SELECT COUNT(*) count FROM assistant_usage WHERE purpose='compact'")?.count)).toBeGreaterThan(0);
        expect(f.app.store.get("SELECT status FROM assistant_usage WHERE purpose='compact'")).toMatchObject({ status: "succeeded" });
        expect(f.app.store.all("SELECT * FROM transcript WHERE role='user'")).toHaveLength(6);
    }, 60_000);
    it("supports three-layer prompt cache ordering, independent routine execution, steward agent management, tool trajectories, and preview API", async () => {
        const f = await fixture();
        const botId = String(f.bots[1].id);
        // 1. Core memory lines keep their order (a new line goes last) + <system-reminder> dynamic tail
        f.app.runtime.memory.core.update(botId, { patch: { about: { add: ["最早创建的记忆"] } }, expectedVersion: 0 });
        f.app.runtime.memory.core.update(botId, { patch: { about: { add: ["后来追加的记忆"] } }, expectedVersion: 1 });
        const promptText = f.app.runtime.memory.prompt(botId);
        expect(promptText.indexOf("最早创建的记忆")).toBeGreaterThan(0);
        expect(promptText.indexOf("最早创建的记忆")).toBeLessThan(promptText.indexOf("后来追加的记忆"));
        // 2. User input gets its own conversation while the routine child keeps running.
        const routine = f.app.routines.save({ botId, name: "后台巡检", prompt: "执行后台例行巡检", scheduleKind: "once", runAt: Date.now() + 60_000 });
        f.fake.scripts.push({ kind: "hang" });
        f.app.routines.runNow(routine.id, id());
        await wait(() => Boolean(f.app.store.get("SELECT task_id FROM routine_occurrences WHERE routine_id=? AND task_id IS NOT NULL", routine.id)));
        const routineTaskId = String(f.app.store.get("SELECT task_id FROM routine_occurrences WHERE routine_id=?", routine.id).task_id);
        await wait(() => f.fake.requests.length === 1);
        expect(f.app.runtime.systemPrompt(routineTaskId)).toContain("<system-reminder>");
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "steward-create", name: "broker", args: JSON.stringify({ action: "agent.create", name: "数据分析师", instructions: "负责表格与统计", expertise: ["数据分析"] }) }] }, { kind: "openai-text", text: "已为你招募数据分析师并查看 `notes.md`。" });
        const creatorTools = JSON.parse(String(f.app.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", botId).policy_json)).tools.filter((tool) => !["device.exec", "device.computer"].includes(tool));
        f.app.store.run("UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?", JSON.stringify({ tools: creatorTools }), botId);
        const userTurn = f.app.agents.send(botId, "帮我招募一位数据分析师同伴", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", userTurn.taskId)?.status === "succeeded");
        expect(approval(f.app)).toBeUndefined();
        expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", routineTaskId)?.status).toBe("running");
        expect(f.app.store.get("SELECT status FROM routine_occurrences WHERE task_id=?", routineTaskId)?.status).toBe("running");
        expect(f.app.store.get("SELECT conversation_id FROM tasks WHERE id=?", userTurn.taskId)?.conversation_id).not.toBe(f.app.store.get("SELECT conversation_id FROM tasks WHERE id=?", routineTaskId)?.conversation_id);
        f.app.runtime.cancel(routineTaskId);
        // 3. Steward agent creation & update verification
        const createdBot = f.app.store.get("SELECT * FROM bots WHERE name='数据分析师' AND status='active'");
        expect(createdBot).toBeTruthy();
        const createdTools = JSON.parse(String(f.app.store.get("SELECT policy_json FROM bot_policies WHERE bot_id=?", createdBot.id).policy_json)).tools;
        expect(createdTools).toContain("device.exec");
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "steward-update", name: "broker", args: JSON.stringify({ action: "agent.update", botId: createdBot.id, instructions: "负责全量统计与图表", expertise: ["统计", "图表"] }) }] }, { kind: "openai-text", text: "已更新同伴资料。" });
        const updateTurn = f.app.agents.send(botId, "更新数据分析师的职责", id());
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", updateTurn.taskId)?.status === "succeeded");
        expect(approval(f.app)).toBeUndefined();
        expect(f.app.store.get("SELECT instructions FROM bots WHERE id=?", createdBot.id)?.instructions).toBe("负责全量统计与图表");
        // 4. Projected tool_steps on assistant messages & /api/preview endpoint
        const messages = f.app.agents.messages(botId);
        const assistantWithSteps = messages.find((m) => m.task_id === userTurn.taskId && m.role === "assistant");
        expect(Array.isArray(assistantWithSteps?.tool_steps)).toBe(true);
        const steps = assistantWithSteps.tool_steps;
        expect(steps[0]).toMatchObject({ tool_name: "agent.create", summary: "数据分析师" });
        const previewRes = await fetch(`${f.app.origin}/api/preview?callId=${encodeURIComponent(steps[0].id)}`, { headers: { Authorization: `Bearer ${f.token}` } });
        expect(previewRes.status).toBe(200);
        const previewBody = await previewRes.json();
        expect(previewBody).toMatchObject({ kind: "tool", title: "agent.create" });
        expect(previewBody.content).toContain("数据分析师");
    }, 40_000);
    it("re-enters an in-flight delegation without Core restart and keeps needs_reconciliation while another unknown call remains", async () => {
        const f = await fixture();
        let releaseChild;
        const childGate = new Promise((resolve) => { releaseChild = resolve; });
        f.fake.scripts.push({ kind: "openai-tool", calls: [{ id: "live-a2a", name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: f.bots[1].id, message: "同进程重入测试" }) }] }, { kind: "openai-text", text: "子任务完成", waitFor: childGate }, { kind: "openai-text", text: "主任务重入恢复完成" });
        const task = f.app.runtime.input(f.conversation, "委派并在运行中恢复", id());
        await wait(() => f.fake.requests.length === 2);
        expect(f.app.store.get("SELECT status FROM tool_calls WHERE provider_tool_call_id='live-a2a'")?.status).toBe("executing");
        // Kill the parent worker in-process without restarting Core, then resume before the child finishes.
        f.app.runtime.workers.get(task).child.kill();
        await wait(() => !f.app.runtime.workers.has(task));
        expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status).toBe("paused");
        expect(f.app.store.get("SELECT status FROM tool_calls WHERE provider_tool_call_id='live-a2a'")?.status).toBe("executing");
        f.app.runtime.resume(task);
        await wait(() => f.app.runtime.workers.has(task) && [...f.app.runtime.pendingReplies.values()].some((pending) => pending.worker.taskId === task));
        releaseChild();
        await wait(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded");
        await wait(() => !f.app.runtime.workers.size);
        expect(f.app.store.all("SELECT * FROM a2a_messages")).toHaveLength(1);
        expect(f.app.store.get("SELECT result_summary FROM tasks WHERE id=?", task)?.result_summary).toBe("主任务重入恢复完成");
        // Settling one device call must not clear needs_reconciliation while another tool call on the task is still unknown.
        await wait(() => Boolean(f.app.gateway.hostDeviceId && f.app.gateway.sockets.has(f.app.gateway.hostDeviceId)));
        const deviceId = f.app.gateway.hostDeviceId;
        const ws = f.app.gateway.sockets.get(deviceId);
        const local = f.app.store.get("SELECT * FROM device_local_grants WHERE device_id=? AND local_grant_id='shared'", deviceId);
        const run = f.app.store.get("SELECT * FROM task_runs WHERE task_id=? ORDER BY started_at DESC LIMIT 1", task);
        const nowMs = Date.now();
        const unknownCallId = id(), deviceCallId = id(), grantId = id(), argHash = hash(deviceCallId);
        f.app.store.transaction(() => {
            f.app.store.run("UPDATE tasks SET status='needs_reconciliation',ended_at=NULL WHERE id=?", task);
            f.app.store.insert("tool_calls", {
                id: unknownCallId, task_id: run.task_id, run_id: run.id, ...f.app.store.scope(),
                conversation_id: run.conversation_id, bot_id: run.bot_id, runtime_session_id: run.runtime_session_id,
                assistant_entry_id: "reconcile-guard", provider_tool_call_id: "unknown-sibling",
                tool_name: "connector.call", tool_version: "1", target_kind: "connector", target_id: "feishu",
                arguments_json: "{}", canonical_envelope: "{}", argument_hash: hash(unknownCallId),
                status: "unknown", authorization_snapshot_json: "{}", created_at: nowMs,
            });
            f.app.store.insert("tool_calls", {
                id: deviceCallId, task_id: run.task_id, run_id: run.id, ...f.app.store.scope(),
                conversation_id: run.conversation_id, bot_id: run.bot_id, runtime_session_id: run.runtime_session_id,
                assistant_entry_id: "reconcile-guard", provider_tool_call_id: "device-sibling",
                tool_name: "device.exec", tool_version: "1", target_kind: "device", target_id: deviceId,
                arguments_json: "{}", canonical_envelope: "{}", argument_hash: argHash,
                status: "executing", authorization_snapshot_json: "{}", created_at: nowMs,
            });
            f.app.store.insert("device_grants", {
                id: grantId, ...f.app.store.scope(), bot_id: run.bot_id, device_id: deviceId,
                local_grant_id: "shared", local_policy_version: local.policy_version, scope_json: local.scope_json,
                status: "active", created_at: nowMs, expires_at: nowMs + 120_000,
            });
            f.app.store.insert("device_calls", {
                id: deviceCallId, ...f.app.store.scope(), bot_id: run.bot_id, device_id: deviceId,
                grant_id: grantId, local_grant_id: "shared", grant_version: 1, local_policy_version: local.policy_version,
                status: "delivered", delivery_count: 1, lease_seq: 1,
                lease_issued_at: nowMs, lease_expires_at: nowMs + 30_000, deadline_at: nowMs + 120_000, created_at: nowMs - 1,
            });
        });
        const payload = { stdout: "ok" }, resultHash = hash(JSON.stringify(payload));
        ws.emit("message", Buffer.from(JSON.stringify({ type: "result", callId: deviceCallId, argumentHash: argHash, result: payload, resultHash, failed: false })), false);
        expect(f.app.store.get("SELECT status FROM tool_calls WHERE id=?", deviceCallId)?.status).toBe("succeeded");
        expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status).toBe("needs_reconciliation");
        expect(f.app.runtime.workers.has(task)).toBe(false);
    }, 60_000);
});
