import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { createWorkspaceService } from "./workspaces.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
// P0: clients reconnect with the assistant they last selected (web `nexbot.selectedAgent`, Apple `selectedBotID`).
// Once that assistant is deleted, the bootstrap reads must not answer 404 "助手不存在" and lock the account out.
const cleanup = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse())
    await close(); });
async function fixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-deleted-reconnect-"));
    cleanup.push(async () => { rmSync(root, { recursive: true, force: true }); });
    const provider = await startFakeIdentity();
    cleanup.push(() => provider.close());
    const options = { dir: root, key: randomBytes(32), token: "synthetic-bootstrap", identity: { fixtureOrigin: provider.origin }, memoryRuntime: false };
    const legacy = await createPersonalApp(options);
    const operator = legacy.store.get("SELECT * FROM user_sessions WHERE id=?", legacy.store.session);
    const challenge = legacy.identity.start({ account: "owner@example.test", name: "Synthetic owner" }, operator);
    const owner = await legacy.identity.respond({ ...challenge, password: " synthetic password " }, operator);
    const secretary = legacy.store.createBot("私人秘书"), other = legacy.store.createBot("Other agent");
    await legacy.close();
    let app = await createWorkspaceService(options);
    cleanup.push(() => app.close());
    async function api(route, token = "", data) {
        const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" }, ...(data ? { method: "POST", body: JSON.stringify(data) } : {}) });
        return { status: response.status, data: await response.json() };
    }
    async function stream(route, token) {
        const abort = new AbortController();
        const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: `Bearer ${token}` }, signal: abort.signal });
        const status = response.status;
        abort.abort();
        await response.body?.cancel().catch(() => { });
        return status;
    }
    async function login(account) {
        const start = await api("auth/start", "", { account, name: "Reconnecting client" });
        expect(start.status).toBe(200);
        const done = await api("auth/respond", "", { ...start.data, password: " synthetic password " });
        expect(done.status).toBe(200);
        return done.data.token;
    }
    async function remove(token, botId) {
        const preview = await api("bots/lifecycle/preview", token, { botId, action: "delete" });
        expect(preview.status).toBe(200);
        const executed = await api("bots/lifecycle/execute", token, { previewId: preview.data.previewId, requestId: "delete-" + botId });
        expect(executed.status).toBe(202);
        for (let attempt = 0; attempt < 100; attempt++) {
            if ((await api("bots/lifecycle/operations/delete-" + botId, token)).data.status === "completed")
                return;
            await new Promise(resolve => setTimeout(resolve, 50));
        }
        throw new Error("cleanup did not finish");
    }
    return { get app() { return app; }, owner, secretary, other, api, stream, login, remove,
        async restart() { await app.close(); app = await createWorkspaceService(options); } };
}
it("lets an account whose remembered assistant was deleted log in and reconnect, without reopening the deleted assistant", async () => {
    const f = await fixture();
    const bootstrap = (bot) => `state?view=workspace&page=chat&bot=${encodeURIComponent(bot)}&conversationId=stale-topic`;
    expect((await f.api(bootstrap(f.secretary), f.owner.token)).data.historySeq).toBeDefined();
    await f.remove(f.owner.token, f.secretary);
    // Same session, then an already-affected account after a Core restart and a fresh password login.
    for (const phase of ["after delete", "after restart"]) {
        if (phase === "after restart")
            await f.restart();
        const token = phase === "after restart" ? await f.login("owner@example.test") : f.owner.token;
        const state = await f.api(bootstrap(f.secretary), token);
        expect(state.status, phase).toBe(200);
        expect(state.data.bots.map(bot => bot.id), phase).toEqual([f.other]);
        expect(state.data.historySeq, phase).toBeUndefined();
        expect((await f.api(`state?bot=${f.secretary}`, token)).status, phase).toBe(200);
        expect(await f.stream(`events?incremental=1&bot=${f.secretary}&conversationId=stale-topic`, token), phase).toBe(200);
        // The client then moves to a live assistant and keeps working.
        expect((await f.api(bootstrap(f.other), token)).data.historySeq, phase).toBeDefined();
        // Explicitly addressing the deleted assistant keeps its 404 everywhere else.
        expect(await f.api(`agents/messages?bot=${f.secretary}`, token), phase).toMatchObject({ status: 404, data: { error: "助手不存在" } });
        expect(await f.api(`agents/topics?bot=${f.secretary}`, token), phase).toMatchObject({ status: 404, data: { error: "助手不存在" } });
        expect((await f.api("agents/input", token, { botId: f.secretary, text: "hello", clientId: "after-" + phase })).status, phase).toBe(404);
        expect((await f.api("bots/lifecycle/preview", token, { botId: f.secretary, action: "delete" })).status, phase).toBe(404);
    }
    // Nothing was restored.
    expect(f.app.store.get("SELECT status,name FROM bots WHERE id=?", f.secretary)).toMatchObject({ status: "deleted", name: "" });
    // Authentication and account isolation are unchanged.
    expect((await f.api(bootstrap(f.secretary))).status).toBe(401);
    expect(await f.stream(`events?incremental=1&bot=${f.secretary}`, "")).toBe(401);
    const stranger = await f.login("other@example.test");
    const foreign = await f.api(bootstrap(f.secretary), stranger);
    expect(foreign.status).toBe(200);
    expect(foreign.data.bots.map(bot => bot.id)).not.toContain(f.other);
    expect(foreign.data.bots.map(bot => bot.id)).not.toContain(f.secretary);
});
it("reconnects to an empty roster after every assistant, including the finance assistant, is deleted", async () => {
    const f = await fixture();
    const finance = f.app.agents.finance();
    expect(await f.api("agents/finance", f.owner.token)).toMatchObject({ status: 200, data: { botId: null } });
    for (const bot of [f.secretary, f.other, finance.botId])
        await f.remove(f.owner.token, bot);
    expect(f.app.store.get("SELECT count(*) n FROM bots WHERE status!='deleted'")).toMatchObject({ n: 0 });
    await f.restart();
    const token = await f.login("owner@example.test");
    for (const bot of [f.secretary, finance.botId]) {
        expect(await f.api("agents/finance", token)).toMatchObject({ status: 200, data: { botId: null } });
        const state = await f.api(`state?view=workspace&page=chat&bot=${bot}&conversationId=stale-topic`, token);
        expect(state.status).toBe(200);
        expect(state.data.bots).toEqual([]);
        expect(await f.stream(`events?incremental=1&bot=${bot}`, token)).toBe(200);
        expect((await f.api(`agents/messages?bot=${bot}`, token)).status).toBe(404);
    }
    // The account can start over with a new assistant; deleted ones stay deleted.
    const created = await f.api("bots", token, { name: "New secretary" });
    expect(created.status).toBe(200);
    const fresh = created.data.id;
    expect((await f.api(`state?view=workspace&page=chat&bot=${fresh}`, token)).data.bots.map(bot => bot.id)).toContain(fresh);
    expect(f.app.store.get("SELECT count(*) n FROM bots WHERE status='deleted'")).toMatchObject({ n: 3 });
});
it("drops a deleted selection inside another account's own workspace without touching the owner's assistants", async () => {
    const f = await fixture();
    const stranger = await f.login("other@example.test");
    const created = await f.api("bots", stranger, { name: "Stranger secretary" });
    expect(created.status).toBe(200);
    const own = created.data.id;
    await f.remove(stranger, own);
    const state = await f.api(`state?view=workspace&page=chat&bot=${own}`, stranger);
    expect(state.status).toBe(200);
    expect(state.data.bots.map(bot => bot.id)).not.toContain(own);
    expect((await f.api(`agents/messages?bot=${own}`, stranger)).status).toBe(404);
    // The owner's workspace never sees the stranger's deletion, and its assistants stay intact.
    const ownerState = await f.api(`state?view=workspace&page=chat&bot=${f.secretary}`, f.owner.token);
    expect(ownerState.data.bots.map(bot => bot.id).sort()).toEqual([f.secretary, f.other].sort());
    expect(ownerState.data.historySeq).toBeDefined();
});
