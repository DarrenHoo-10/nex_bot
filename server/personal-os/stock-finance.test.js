import { randomBytes } from "node:crypto";
import { createServer } from "node:http";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, expect, it } from "vitest";
import { createWorkspaceService } from "./workspaces.ts";
import { connectorAccess } from "./connectors.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
const closes = [];
afterEach(async () => { for (const close of closes.splice(0).reverse())
    await close(); });
async function fixture() {
    const provider = await startFakeIdentity();
    closes.push(() => provider.close());
    const serviceKey = randomBytes(32).toString("hex");
    const scope = { issuer: provider.origin, subject: "synthetic-other-uid", coreId: "fixture-core", instanceId: "fixture-stock", delegationId: "fixture-binding" };
    const state = { token: "first-lease", revoked: false, loggedIn: true, renewals: 0, publicEnd: 7, privateEnd: 11, wrongPublicView: false, tools: ["call_api"] };
    const operations = [];
    const server = createServer((request, response) => {
        void (async () => {
            const url = new URL(request.url, "http://localhost");
            const send = (code, data) => {
                response.writeHead(code, { "Content-Type": "application/json" });
                response.end(JSON.stringify(data));
            };
            let raw = "";
            for await (const chunk of request)
                raw += chunk;
            const data = raw ? JSON.parse(raw) : {};
            const grant = () => ({ ...scope, delegationToken: state.token, refreshToken: "fixture-renewal", expiresAt: Date.now() + 900_000 });
            const route = url.pathname.replace("/api/v1/finance/", "");
            if (request.headers.authorization !== "Bearer " + serviceKey || state.revoked)
                return send(401, {});
            if (route === "session-exchanges/redeem")
                return send(data.code === "verified" ? 200 : 401, grant());
            if (route === "delegations/renew") {
                if (!state.loggedIn || data.refreshToken !== "fixture-renewal" || data.delegationId !== scope.delegationId)
                    return send(401, {});
                state.renewals++;
                state.token = "renewal-" + state.renewals;
                return send(200, grant());
            }
            const isPublic = route === "reports/public-events";
            if (isPublic ? request.headers["x-finance-subscription"] !== "fixture-renewal" :
                !state.loggedIn || request.headers["x-finance-delegation"] !== state.token)
                return send(401, {});
            if (route === "tools")
                return send(200, { tools: state.tools.map(name => ({ name, description: "fixture", inputSchema: { type: "object" } })) });
            if (route === "tools/call") {
                operations.push({ ...data, audience: request.headers["x-finance-audience"] });
                return send(200, { ok: true, evidence: { marketTimestamp: null } });
            }
            if (route === "delegations/verify")
                return send(200, grant());
            if (route === "history")
                return send(200, { messages: [], nextCursor: 0, hasMore: false });
            if (isPublic || route === "reports/events") {
                const end = isPublic ? state.publicEnd : state.privateEnd;
                const audience = isPublic && !state.wrongPublicView ? "public" : "private";
                const event = { cursor: end, instanceId: scope.instanceId, reportId: (isPublic ? "public-" : "private-") + end,
                    version: "v1", kind: "market_review", tradingDay: isPublic ? "2026-11-09" : null,
                    views: [{ audience, content: "fixture", verified: true }] };
                const empty = url.searchParams.has("head") || Number(url.searchParams.get("after")) >= end;
                return send(200, { events: empty ? [] : [event], nextCursor: end });
            }
            send(404, {});
        })().catch(() => { response.writeHead(500); response.end(); });
    });
    await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
    const remote = `http://127.0.0.1:${server.address().port}`;
    closes.push(() => new Promise(resolve => { server.close(() => resolve()); server.closeAllConnections(); }));
    const dir = mkdtempSync(path.join(tmpdir(), "nex-finance-gateway-"));
    closes.push(async () => { rmSync(dir, { recursive: true, force: true }); });
    const options = { dir, key: randomBytes(32), token: "synthetic-bootstrap", identity: { fixtureOrigin: provider.origin }, memoryRuntime: false,
        stock: { url: remote, token: serviceKey, coreId: scope.coreId, instanceId: scope.instanceId } };
    const service = await createWorkspaceService(options);
    closes.push(() => service.close());
    const api = async (route, credential, data) => {
        const res = await fetch(service.origin + "/api/" + route, { method: data ? "POST" : "GET",
            headers: { Authorization: "Bearer " + credential, "Content-Type": "application/json", ...(credential === options.token ? { Cookie: "nex-bootstrap=" + options.token } : {}) }, ...(data ? { body: JSON.stringify(data) } : {}) });
        return { status: res.status, data: await res.json() };
    };
    const exchange = () => api("finance/exchange", serviceKey, { instanceId: scope.instanceId, code: "verified" });
    const owner = await api("auth/start", options.token, { account: "owner@example.test", name: "Owner" });
    expect(owner.status).toBe(200);
    const ownerLogin = await api("auth/respond", options.token, { ...owner.data, password: " synthetic password " });
    expect(ownerLogin.status).toBe(200);
    return { service, api, state, exchange, operations, scope, ownerToken: String(ownerLogin.data.token) };
}
it("routes a verified Stock subject to the same native workspace, and confines its browser credential to finance", async () => {
    const f = await fixture();
    const first = await f.exchange();
    expect(first.status).toBe(200);
    const newLogin = await f.api("auth/start", "", { account: "other@example.test", name: "Test" });
    const native = await f.api("auth/respond", "", { ...newLogin.data, password: " synthetic password " });
    expect(native.status).toBe(200);
    const grant = first.data, stock = String(grant.token);
    expect(await f.api("agents/finance", f.ownerToken)).toMatchObject({ status: 200, data: { botId: null } });
    const ownerRoster = (await f.api("state?view=workspace&page=chat", f.ownerToken)).data.bots;
    expect(ownerRoster.map(bot => bot.id)).not.toContain(grant.botId);
    expect((await f.api("agents/finance", String(native.data.token))).data.botId).toBe(grant.botId);
    const nativeToken = String(native.data.token);
    const other = await f.api("bots", nativeToken, { name: "Another assistant" });
    expect(other.status).toBe(200);
    const roster = (await f.api("state?view=workspace&page=chat", nativeToken)).data.bots;
    expect(roster.filter(bot => bot.chat_mode === "topics").map(bot => bot.id)).toEqual([grant.botId]);
    expect(roster).toContainEqual(expect.objectContaining({ id: other.data.id }));
    expect((await f.exchange()).data.botId).toBe(grant.botId);
    expect(f.service.workspaces.size).toBe(1);
    expect((await f.api("state", stock)).status).toBe(403);
    expect((await f.api("agents/topics?bot=some-other-agent", stock)).status).toBe(403);
    expect((await f.api("events", stock)).status).toBe(403);
    expect((await f.api("finance/aliases", stock)).status).toBe(200);
    expect((await f.api("finance/alias?sessionId=unknown", stock)).status).toBe(404);
    expect((await f.api("finance/exchange", stock, { code: "verified", instanceId: f.scope.instanceId })).status).toBe(401);
    f.state.revoked = true;
    expect((await f.api("agents/finance", stock)).status).toBe(401);
    expect((await f.api("agents/finance", String(native.data.token))).status).toBe(200);
});
it("keeps ordinary chat and existing topics independent of legacy finance role rows", async () => {
    const f = await fixture();
    const start = await f.api("auth/start", "", { account: "other@example.test", name: "Test" });
    const login = await f.api("auth/respond", "", { ...start.data, password: " synthetic password " });
    const token = String(login.data.token);
    const app = [...f.service.workspaces.values()][0];
    const state = () => f.api("state?view=workspace&page=chat", token);
    const discover = () => f.api("agents/finance", token);
    const original = (await state()).data.bots;
    expect(await discover()).toMatchObject({ status: 200, data: { botId: null } });
    expect((await state()).data.bots).toEqual(original);
    expect(app.store.get("SELECT bot_id FROM agent_roles WHERE role='finance_assistant'")).toBeUndefined();
    // Reproduce an upgraded workspace that renamed a contact created by the old chat screen.
    const { botId } = app.agents.finance();
    app.store.run("UPDATE bots SET name=? WHERE id=?", "Legacy contact", botId);
    const topic = app.agents.createTopic(botId, { title: "Earlier discussion", audience: "private" });
    expect(await discover()).toMatchObject({ status: 200, data: { botId: null } });
    const bots = (await state()).data.bots;
    const contact = bots.find(bot => bot.id === botId);
    expect(contact?.topic_count).toBe(1);
    expect(contact?.chat_mode).toBeUndefined();
    expect((await f.api(`agents/topics?bot=${botId}`, token)).data.topics).toContainEqual(expect.objectContaining({ conversationId: topic.conversationId }));
    expect(app.store.get("SELECT instance_id FROM stock_finance_bindings")).toBeUndefined();
});
it("restores continuous chat when the Stock connector is disabled and reuses the contact when re-enabled", async () => {
    const f = await fixture();
    const { data: grant } = await f.exchange();
    const app = [...f.service.workspaces.values()][0];
    const setEnabled = (enabled) => app.store.run("UPDATE personal_connectors SET enabled=? WHERE kind='stock-finance'", enabled);
    setEnabled(0);
    expect(app.finance.connectedAssistantId()).toBeUndefined();
    expect((await f.exchange()).status).toBe(403);
    setEnabled(1);
    expect(app.finance.connectedAssistantId()).toBe(grant.botId);
    expect((await f.exchange()).data.botId).toBe(grant.botId);
});
it("renews an accepted task separately from the browser lease, and stops at verified upstream revocation", async () => {
    const f = await fixture();
    const { data: grant } = await f.exchange();
    const app = [...f.service.workspaces.values()][0];
    const session = await app.finance.authenticate(String(grant.token));
    expect(session).toBeTruthy();
    const sid = String(session.id);
    app.store.run("UPDATE stock_finance_bindings SET expires_at=0");
    app.store.run("UPDATE user_sessions SET created_at=1,expires_at=2 WHERE id=?", sid);
    expect(app.finance.locallyAllowed(String(grant.token))).toBeUndefined();
    expect(await Promise.all([app.finance.authorizeTask(sid), app.finance.authorizeTask(sid)])).toEqual([true, true]);
    expect(f.state.renewals).toBe(1);
    expect(await app.finance.authorizeBoundOwner()).toBe(true);
    f.state.loggedIn = false;
    await expect(app.finance.authorizeTask(sid)).rejects.toMatchObject({ status: 401 });
    await expect(app.finance.authorizeBoundOwner()).rejects.toMatchObject({ status: 401 });
});
it("starts at the archive head, retains each undelivered cursor, and processes public subscriptions after private logout", async () => {
    const f = await fixture();
    await f.exchange();
    const app = [...f.service.workspaces.values()][0];
    const received = [];
    const deliver = (report) => { received.push(report.reportId); return { durable: true }; };
    await app.finance.pollReports(deliver);
    expect(received).toEqual([]);
    f.state.loggedIn = false;
    f.state.publicEnd++;
    await expect(app.finance.pollReports(() => ({ durable: false }))).rejects.toThrow();
    await expect(app.finance.pollReports(deliver)).rejects.toMatchObject({ status: 401 });
    expect(received).toEqual(["public-8"]);
    f.state.wrongPublicView = true;
    f.state.publicEnd++;
    await expect(app.finance.pollReports(deliver)).rejects.toMatchObject({ status: 502 });
    expect(received).toEqual(["public-8"]);
    f.state.loggedIn = true;
    f.state.wrongPublicView = false;
    f.state.privateEnd++;
    await app.finance.pollReports(deliver);
    expect(received.sort()).toEqual(["private-12", "public-8", "public-9"]);
    await app.finance.pollReports(deliver);
    expect(received).toHaveLength(3);
});
it("discovers newly added financial tools and serves them to every assistant", async () => {
    const f = await fixture();
    await f.exchange();
    const app = [...f.service.workspaces.values()][0];
    const connector = () => app.store.get("SELECT id,version,tools_json FROM personal_connectors WHERE kind='stock-finance'");
    app.store.createBot("Other");
    f.state.tools.push("strategy_inputs");
    await app.finance.testConnector(String(connector().id), connector().version, async () => { });
    expect(JSON.parse(String(connector().tools_json)).map((tool) => tool.name)).toContain("strategy_inputs");
    const args = { action: "connector.call", connectorId: String(connector().id), connectorVersion: Number(connector().version), tool: "strategy_inputs", parameters: {} };
    expect(() => connectorAccess(app.store, args)).not.toThrow();
});
it("renews native history access after the Stock browser lease expires and fails closed when the owner logs out upstream", async () => {
    const f = await fixture();
    const exchange = await f.exchange();
    const grant = exchange.data;
    const started = await f.api('auth/start', '', { account: 'other@example.test', name: 'Native history fixture' });
    const native = await f.api('auth/respond', '', { ...started.data, password: ' synthetic password ' });
    expect(native.status).toBe(200);
    const app = [...f.service.workspaces.values()][0], stock = await app.finance.authenticate(String(grant.token));
    expect(stock).toBeTruthy();
    app.store.run('UPDATE stock_finance_bindings SET expires_at=0');
    app.store.run('UPDATE user_sessions SET created_at=1,expires_at=2 WHERE id=?', stock.id);
    expect((await f.api('finance/aliases', String(native.data.token))).status).toBe(200);
    expect(f.state.renewals).toBe(1);
    f.state.loggedIn = false;
    expect((await f.api('finance/aliases', String(native.data.token))).status).toBe(401);
});
