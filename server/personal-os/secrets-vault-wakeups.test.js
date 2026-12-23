import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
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
async function until(check, timeoutMs, label) {
    const end = Date.now() + timeoutMs;
    while (!check()) {
        if (Date.now() > end)
            throw new Error(`Timed out waiting for ${label}`);
        await new Promise((r) => setTimeout(r, 30));
    }
}
describe("vault wakeup scheduler", () => {
    it("does not let a page of busy-session wakeups starve an idle session, and delivers the busy ones once idle", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-vault-wakeups-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const model = await startFakeModel();
        cleanups.push(() => model.close());
        const app = await createPersonalApp({ dir, key: randomBytes(32), token: `tok-${randomUUID()}`, identity: false, hostDevice: false, memoryRuntime: false });
        cleanups.push(() => app.close());
        app.store.saveConfig({ provider: "openai", endpoint: `${model.origin}/v1`, model: "fixture-wakeups", apiKey: "synthetic" });
        const busyBot = app.store.createBot("忙碌助手", "test");
        const busyConv = app.store.createConversation(busyBot, "忙碌对话");
        const idleBot = app.store.createBot("空闲助手", "test");
        const idleConv = app.store.createConversation(idleBot, "空闲对话");
        const busyTask = `busy-${randomUUID()}`;
        app.store.insert("tasks", {
            id: busyTask,
            ...app.store.scope(),
            conversation_id: busyConv,
            bot_id: busyBot,
            initiated_by_session_id: app.store.session,
            authorized_session_id: app.store.session,
            objective: "busy",
            status: "running",
            legacy_max_model_calls: 1,
            legacy_max_tool_calls: 1,
            legacy_token_budget: 1,
            legacy_deadline_at: Date.now() + 60_000,
            created_at: Date.now(),
        });
        // More due wakeups for the busy session than one scheduler page holds, all older than the idle session's one.
        const base = Date.now() - 60_000;
        const wakeup = (requestId, botId, conversationId, createdAt) => app.store.insert("vault_wakeups", {
            request_id: requestId,
            target_kind: "bot",
            target_id: botId,
            conversation_id: conversationId,
            content: `[密钥已保存] ${requestId}`,
            session_id: app.store.session,
            source_key: `secret-submit:${requestId}`,
            status: "pending",
            attempts: 0,
            next_at: 0,
            created_at: createdAt,
        });
        const busyIds = Array.from({ length: 60 }, (_, index) => `busy-wakeup-${String(index).padStart(2, "0")}`);
        busyIds.forEach((requestId, index) => wakeup(requestId, busyBot, busyConv, base + index));
        wakeup("idle-wakeup", idleBot, idleConv, base + 1_000);
        const status = (requestId) => app.store.get("SELECT status FROM vault_wakeups WHERE request_id=?", requestId)?.status;
        model.scripts.push({ kind: "openai-text", text: "空闲会话已收到密钥。" });
        app.changed();
        await until(() => status("idle-wakeup") === "delivered", 4_000, "idle session wakeup behind busy rows");
        // Busy rows stay pending and were pushed back rather than retried in place.
        const busyRows = app.store.all("SELECT status, attempts, next_at FROM vault_wakeups WHERE request_id LIKE 'busy-wakeup-%'");
        expect(busyRows).toHaveLength(60);
        expect(busyRows.every((row) => row.status === "pending" && Number(row.attempts) >= 1 && Number(row.next_at) > Date.now() - 5_000)).toBe(true);
        // Long backoff must not delay delivery once the busy conversation is idle again.
        app.store.run("DELETE FROM vault_wakeups WHERE request_id LIKE 'busy-wakeup-%' AND request_id<>?", busyIds[0]);
        app.store.run("UPDATE vault_wakeups SET next_at=? WHERE request_id=?", Date.now() + 10 * 60_000, busyIds[0]);
        model.scripts.push({ kind: "openai-text", text: "忙碌会话结束后收到密钥。" });
        app.runtime.finishTask(busyTask, "succeeded", "done");
        await until(() => status(busyIds[0]) === "delivered", 4_000, "busy session wakeup after idle");
    }, 30_000);
});
