import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { WebSocket } from "ws";
import { createPersonalApp } from "./index.ts";
import { CoreStore } from "./store.ts";
import { Vault, VaultError } from "./vault.ts";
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
function makeTempDir(prefix) {
    const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    return dir;
}
async function until(check, timeoutMs = 10_000) {
    const end = Date.now() + timeoutMs;
    while (!(await check())) {
        if (Date.now() > end)
            throw new Error("Timed out");
        await new Promise((r) => setTimeout(r, 20));
    }
}
describe("P2 review fixes regression tests", () => {
    it("P2-2: cleans up DeviceGateway callMasks on unknown, cancelTask, close, and TTL expiry", async () => {
        const dir = makeTempDir("nex-p2-2-");
        const app = await createPersonalApp({
            dir,
            key: randomBytes(32),
            token: `tok-p2-2-${randomUUID()}`,
            identity: false,
            hostDevice: false,
            memoryRuntime: false,
        });
        cleanups.push(() => app.close());
        app.store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:1/v1", model: "fixture", apiKey: "synthetic" });
        const botId = app.store.createBot("P2-2 助手", "test");
        const item = app.vault.putDirect({
            requester: "user",
            actor: "user:s1",
            scene: "Mask Cleanup Key",
            form: { fields: [{ key: "k", label: "K", type: "password", required: true }] },
            values: { k: "sk-p2-2-cleanup-secret" },
        });
        const paired = app.gateway.pair("P2-2-Device");
        const wsUrl = app.origin.replace(/^http/, "ws") + "/dcp/v1/connect";
        const ws = new WebSocket(wsUrl, { headers: { Authorization: `Bearer ${paired.token}` } });
        cleanups.push(() => { try {
            ws.close();
        }
        catch { /* ignore */ } });
        await new Promise((resolve, reject) => {
            ws.once("open", () => resolve());
            ws.once("error", reject);
        });
        ws.send(JSON.stringify({
            type: "hello",
            policyVersion: 1,
            read: true,
            exec: true,
            computer: false,
            platform: "macos",
            identity: { hostname: "p2-2", supported: ["device.exec", "secret-material"] },
        }));
        await until(() => Boolean(app.store.get("SELECT policy_version FROM device_local_grants WHERE device_id=?", paired.deviceId)));
        const startCall = (callId, taskId) => {
            const convId = app.store.createConversation(botId, callId);
            const rtId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId).id);
            const conn = app.store.defaultConnection();
            const args = { action: "device.exec", deviceId: paired.deviceId, command: "echo ok", secretEnv: { TOK: `${item.id}.k` } };
            app.store.insert("tasks", {
                id: taskId,
                ...app.store.scope(),
                conversation_id: convId,
                bot_id: botId,
                initiated_by_session_id: app.store.session,
                authorized_session_id: app.store.session,
                objective: callId,
                status: "running",
                legacy_max_model_calls: 1,
                legacy_max_tool_calls: 1,
                legacy_token_budget: 1,
                legacy_deadline_at: Date.now() + 1,
                created_at: Date.now(),
            });
            app.store.insert("task_runs", {
                id: `run-${callId}`,
                task_id: taskId,
                ...app.store.scope(),
                conversation_id: convId,
                bot_id: botId,
                runtime_session_id: rtId,
                run_no: 1,
                worker_instance_id: "w1",
                model_connection_id: conn.id,
                model_connection_version: conn.version,
                model_id: "fixture",
                status: "active",
                started_at: Date.now(),
            });
            app.store.insert("tool_calls", {
                id: callId,
                task_id: taskId,
                run_id: `run-${callId}`,
                ...app.store.scope(),
                conversation_id: convId,
                bot_id: botId,
                runtime_session_id: rtId,
                assistant_entry_id: `e-${callId}`,
                provider_tool_call_id: `p-${callId}`,
                tool_name: "device.exec",
                tool_version: "1",
                target_kind: "device",
                target_id: paired.deviceId,
                arguments_json: JSON.stringify(args),
                canonical_envelope: JSON.stringify(args),
                argument_hash: "b".repeat(64),
                status: "executing",
                authorization_snapshot_json: JSON.stringify({ localPolicyVersion: 1 }),
                created_at: Date.now(),
            });
            const callRow = app.store.get("SELECT * FROM tool_calls WHERE id=?", callId);
            const promise = app.gateway.execute(callRow, args);
            // Avoid unhandled rejection warning when cancelled/unknown
            promise.catch(() => { });
            return promise;
        };
        const callMasks = app.gateway.callMasks;
        // 1) `unknown` message must clear callMasks
        const p1 = startCall("call-p2-unknown", "task-p2-unknown");
        await until(() => callMasks.has("call-p2-unknown"));
        ws.send(JSON.stringify({ type: "unknown", callId: "call-p2-unknown" }));
        await expect(p1).rejects.toThrow(/未知/);
        expect(callMasks.has("call-p2-unknown")).toBe(false);
        // Clear unknown status so next call can proceed on same device
        app.store.run("UPDATE device_calls SET status='failed', result_json='{}', result_hash=?, received_at=? WHERE id=?", "c".repeat(64), Date.now(), "call-p2-unknown");
        // 2) `cancelTask` must clear callMasks
        const p2 = startCall("call-p2-cancel", "task-p2-cancel");
        await until(() => callMasks.has("call-p2-cancel"));
        app.gateway.cancelTask("task-p2-cancel");
        await expect(p2).rejects.toThrow(/停止/);
        expect(callMasks.has("call-p2-cancel")).toBe(false);
        app.store.run("UPDATE device_calls SET status='failed', result_json='{}', result_hash=?, received_at=? WHERE id=?", "d".repeat(64), Date.now(), "call-p2-cancel");
        // 3) TTL sweep in heartbeat / pruneExpiredCallMasks must clear stale entries
        const p3 = startCall("call-p2-ttl", "task-p2-ttl");
        await until(() => callMasks.has("call-p2-ttl"));
        const pruneFn = app.gateway.pruneExpiredCallMasks;
        expect(typeof pruneFn).toBe("function");
        pruneFn.call(app.gateway, Date.now() + 20 * 60_000);
        expect(callMasks.has("call-p2-ttl")).toBe(false);
        // 4) gateway.close() clears any remaining callMasks
        app.store.run("UPDATE device_calls SET status='failed', result_json='{}', result_hash=?, received_at=? WHERE id=?", "e".repeat(64), Date.now(), "call-p2-ttl");
        app.gateway.close();
        expect(callMasks.size).toBe(0);
        void p3;
    });
    it("P2-3: enforces max 3 pending fill cards per CLI session requester", () => {
        const dir = makeTempDir("nex-p2-3-");
        const store = new CoreStore(dir, randomBytes(32), "tok-p2-3");
        cleanups.push(() => store.close());
        const vault = new Vault(store);
        const form = { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] };
        const req1 = "cli:dev1:claude:sess1";
        const req2 = "cli:dev1:claude:sess2";
        vault.createFill({ requester: req1, scene: "CLI Scene 1", form, cliRequestId: "c1" });
        vault.createFill({ requester: req1, scene: "CLI Scene 2", form, cliRequestId: "c2" });
        vault.createFill({ requester: req1, scene: "CLI Scene 3", form, cliRequestId: "c3" });
        // Replacing same scene on req1 supersedes and stays within limit
        vault.createFill({ requester: req1, scene: "CLI Scene 3", form, cliRequestId: "c3b" });
        // 4th distinct pending fill card on same CLI session MUST fail with 429!
        let caught;
        try {
            vault.createFill({ requester: req1, scene: "CLI Scene 4", form, cliRequestId: "c4" });
        }
        catch (e) {
            caught = e;
        }
        expect(caught).toBeInstanceOf(VaultError);
        expect(caught.status).toBe(429);
        // Independent CLI session is NOT blocked by req1's pending cards
        const other = vault.createFill({ requester: req2, scene: "CLI Other Session", form, cliRequestId: "c5" });
        expect(other.status).toBe("pending");
    });
});
