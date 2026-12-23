import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { evaluateTool } from "./policy.ts";
import { searchTools } from "./tool-catalog.ts";
const cleanups = [];
afterEach(async () => {
    for (const fn of cleanups.splice(0).reverse()) {
        try {
            await fn();
        }
        catch {
            /* ignore cleanup errors */
        }
    }
});
async function startApp() {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexbot-m3-"));
    const token = `tok-${randomUUID()}`;
    const app = await createPersonalApp({
        dir,
        key: randomBytes(32),
        token,
        identity: false,
        hostDevice: false,
        memoryRuntime: false,
    });
    cleanups.push(async () => {
        await app.close();
        rmSync(dir, { recursive: true, force: true });
    });
    const botId = app.store.createBot("密钥测试助手", "test");
    return { app, token, botId };
}
describe("M3: HTTP API, card message projection, wakeups, and policy/catalog", () => {
    it("exposes secret.* tools in policy and catalog, requiring approval for secret.delete only in standard mode", async () => {
        const { app, botId } = await startApp();
        const item = app.vault.putDirect({
            requester: "user",
            actor: "user:1",
            scene: "Catalog Test",
            form: { fields: [{ key: "api_key", label: "API Key", type: "password" }] },
            values: { api_key: "sk-test-catalog-9999" },
        });
        // Full mode (default): secret.delete does not require approval
        expect(evaluateTool(app.store, botId, { action: "secret.delete", secretId: item.id, expectedVersion: 1 }).approvalRequired).toBe(false);
        // Standard mode: secret.delete requires approval
        app.agents.updateApprovalMode({ id: botId, mode: "standard", version: 1 });
        expect(evaluateTool(app.store, botId, { action: "secret.delete", secretId: item.id, expectedVersion: 1 }).approvalRequired).toBe(true);
        // Tool catalog discovery includes secret.*
        const found = searchTools(app.store, botId, { query: "secret" });
        const actions = found.items.map((entry) => entry.action);
        expect(actions).toContain("secret.list");
        expect(actions).toContain("secret.request");
        expect(actions).toContain("secret.reveal");
        expect(actions).toContain("secret.rename");
        expect(actions).toContain("secret.delete");
    });
    it("handles full HTTP lifecycle with no-store headers, auth enforcement, card projection, and wakeup", async () => {
        const { app, token, botId } = await startApp();
        const headers = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
        // Unauthenticated & device token rejected
        const unauth = await fetch(`${app.origin}/api/secrets`);
        expect(unauth.status).toBe(401);
        const devicePair = app.gateway.pair("OtherPC");
        const deviceReq = await fetch(`${app.origin}/api/secrets`, {
            headers: { Authorization: `Bearer ${devicePair.token}` },
        });
        expect(deviceReq.status).toBe(401);
        // Create a fill card attached to a message in the assistant stream
        const convId = app.store.createConversation(botId, "主对话");
        app.store.run("INSERT OR REPLACE INTO assistant_conversations VALUES(?,?)", botId, convId);
        const fill = app.vault.createFill({
            requester: `bot:${botId}`,
            scene: "DeepSeek API",
            form: {
                fields: [
                    { key: "base_url", label: "Base URL", type: "url", default: "https://api.deepseek.com" },
                    { key: "api_key", label: "API Key", type: "password" },
                ],
            },
            conversationId: convId,
        });
        const msgId = app.agents.publish(botId, "assistant", "message", "请填写「DeepSeek API」", `secret:${fill.requestId}`, null, null, Date.now(), convId);
        app.vault.attachMessage(fill.requestId, msgId);
        // Message projection attaches SecretCardView without any value
        const projectedBefore = app.agents.messages(botId);
        const cardMsg = projectedBefore.find((m) => m.id === msgId);
        expect(cardMsg.secret).toMatchObject({
            requestId: fill.requestId,
            kind: "fill",
            scene: "DeepSeek API",
            status: "pending",
            update: false,
        });
        // Submit fill card via HTTP
        const canary = `NEXBOT-CANARY-${randomUUID()}`;
        const submitRes = await fetch(`${app.origin}/api/secret-requests/${fill.requestId}/submit`, {
            method: "POST",
            headers,
            body: JSON.stringify({ values: { base_url: "https://api.deepseek.com", api_key: canary } }),
        });
        expect(submitRes.status).toBe(200);
        expect(submitRes.headers.get("cache-control")).toBe("no-store");
        const submitJson = (await submitRes.json());
        expect(submitJson.itemId).toMatch(/^sec_[a-z2-7]{12}$/);
        // Projected message now shows provided status, never the value
        const projectedAfter = app.agents.messages(botId);
        expect(JSON.stringify(projectedAfter)).not.toContain(canary);
        expect(projectedAfter.find((m) => m.id === msgId).secret?.status).toBe("provided");
        // GET /api/secrets & GET /api/secrets/:id
        const listRes = await fetch(`${app.origin}/api/secrets`, { headers: { Authorization: `Bearer ${token}` } });
        expect(listRes.status).toBe(200);
        expect(listRes.headers.get("cache-control")).toBe("no-store");
        const listBody = (await listRes.json());
        expect(listBody.items).toHaveLength(1);
        expect(JSON.stringify(listBody)).not.toContain(canary);
        const detailRes = await fetch(`${app.origin}/api/secrets/${submitJson.itemId}`, {
            headers: { Authorization: `Bearer ${token}` },
        });
        expect(detailRes.status).toBe(200);
        const detailBody = (await detailRes.json());
        expect(detailBody.events.some((e) => e.action === "create")).toBe(true);
        expect(JSON.stringify(detailBody)).not.toContain(canary);
        // Reveal ticket + one-time reveal + 409 on replay
        const ticketRes = await fetch(`${app.origin}/api/secrets/${submitJson.itemId}/reveal-ticket`, {
            method: "POST",
            headers: { Authorization: `Bearer ${token}` },
        });
        expect(ticketRes.status).toBe(200);
        const ticket = (await ticketRes.json());
        const reveal1 = await fetch(`${app.origin}/api/secret-requests/${ticket.requestId}/reveal`, {
            method: "POST",
            headers: { Authorization: `Bearer ${token}` },
        });
        expect(reveal1.status).toBe(200);
        expect(reveal1.headers.get("cache-control")).toBe("no-store");
        const revealed = (await reveal1.json());
        expect(revealed.values.api_key).toBe(canary);
        expect(revealed.ttlMs).toBe(30_000);
        const reveal2 = await fetch(`${app.origin}/api/secret-requests/${ticket.requestId}/reveal`, {
            method: "POST",
            headers: { Authorization: `Bearer ${token}` },
        });
        expect(reveal2.status).toBe(409);
        // PATCH, DELETE, and POST restore
        const patchRes = await fetch(`${app.origin}/api/secrets/${submitJson.itemId}`, {
            method: "PATCH",
            headers,
            body: JSON.stringify({ expectedVersion: 1, scene: "DeepSeek V3", values: { api_key: "" } }),
        });
        expect(patchRes.status).toBe(200);
        const delRes = await fetch(`${app.origin}/api/secrets/${submitJson.itemId}`, {
            method: "DELETE",
            headers: { Authorization: `Bearer ${token}` },
        });
        expect(delRes.status).toBe(200);
        const delJson = (await delRes.json());
        const restoreRes = await fetch(`${app.origin}/api/secrets/${submitJson.itemId}/restore`, {
            method: "POST",
            headers,
            body: JSON.stringify({ expectedVersion: delJson.version }),
        });
        expect(restoreRes.status).toBe(200);
        // Dismiss card sends wakeup cleanly
        const fill2 = app.vault.createFill({
            requester: `bot:${botId}`,
            scene: "Dismiss Me",
            form: { fields: [{ key: "pwd", label: "密码", type: "password" }] },
            conversationId: convId,
        });
        const dismissRes = await fetch(`${app.origin}/api/secret-requests/${fill2.requestId}/dismiss`, {
            method: "POST",
            headers: { Authorization: `Bearer ${token}` },
        });
        expect(dismissRes.status).toBe(200);
        expect(app.vault.getRequest(fill2.requestId)?.status).toBe("dismissed");
    });
});
