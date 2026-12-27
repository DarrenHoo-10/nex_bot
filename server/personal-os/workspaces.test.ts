import { createHmac, randomBytes } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, expect, it, vi } from "vitest";
import { DICTATION_PATH } from "../../shared/dictation.ts";
import * as dictationConfiguration from "./dictation/configuration.ts";
import type { DictationProvider } from "./dictation/provider.ts";
import { createPersonalApp, type AppOptions } from "./index.ts";
import { createWorkspaceService } from "./workspaces.ts";
import { startFakeGithub } from "./testing/fake-github.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";

const cleanup: Array<() => Promise<void>> = [];
interface FixtureBody {
  status?: string;
  email?: string;
  resendAfterSeconds?: number;
  autoLoginFailed?: boolean;
  needsNickname?: boolean;
  suggestedNickname?: string;
  token: string; sessionId: string; coreId: string; id: string; taskId: string;
  deviceId: string; documentId: string; version: number; authenticated: boolean;
  nickname?: string; isCustom?: boolean;
  quota?: { used: number; limit: number; remaining: number; resetAt: number | null; window: "month" };
  account?: {
    displayName?: string;
    nickname?: string;
    nicknameIsCustom?: boolean;
    needsNickname?: boolean;
    suggestedNickname?: string;
    nicknameQuota?: { used: number; limit: number; remaining: number; resetAt: number | null; window: "month" };
  };
  bots: Array<{ id: string; name: string }>; connectors: unknown[];
  sync?: { coreId: string; workspaceCoreId?: string };
  node: { connected: boolean }; onlineDevices: string[];
}
afterEach(async () => { for (const close of cleanup.splice(0).reverse()) await close(); });
async function fixture(githubOrigin?: string, extra: Pick<AppOptions, "maxWorkspaces" | "userServiceSecret" | "phoneLoginEnabled"> = {}, identityOptions?: { displayName?: string }) {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-accounts-fixture-"));
  cleanup.push(async () => { rmSync(root, { recursive: true, force: true }); });
  const provider = await startFakeIdentity(identityOptions), model = await startFakeModel();
  cleanup.push(() => provider.close(), () => model.close());
  const options = { ...(githubOrigin ? { github: { fixtureOrigin: githubOrigin }, publicOrigin: "https://nex.example.test" } : {}), dir: root, key: randomBytes(32), token: "synthetic-bootstrap", identity: { fixtureOrigin: provider.origin }, ...extra };
  const legacy = await createPersonalApp(options);
  const operator = legacy.store.get("SELECT * FROM user_sessions WHERE id=?", legacy.store.session)!;
  const challenge = legacy.identity!.start({ account: "owner@example.test", name: "Original owner" }, operator);
  const owner = await legacy.identity!.respond({ ...challenge, password: " synthetic password " }, operator);
  legacy.store.createBot("Original private agent");
  await legacy.close();
  let app = await createWorkspaceService(options);
  cleanup.push(() => app.close());
  async function api(route: string, token = "", data?: unknown, headers: Record<string, string> = {}) {
    const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", ...headers }, ...(data ? { method: "POST", body: JSON.stringify(data) } : {}) });
    return { status: response.status, data: await response.json() as FixtureBody };
  }
  async function login(account = "other@example.test", password = " synthetic password ") {
    const start = await api("auth/start", "", { account, name: "Separate client" });
    expect(start.status).toBe(200);
    return api("auth/respond", "", { ...start.data, password });
  }
  return { get app() { return app; }, root, options, owner, provider, model, api, login,
    async restart() { await app.close(); app = await createWorkspaceService(options); } };
}

it("preserves the original owner, provisions only after verification, and keeps the existing client protocol", async () => {
  const f = await fixture();
  expect((await f.api("state", f.owner.token)).data.bots[0].name).toBe("Original private agent");
  expect((await f.login(undefined, "wrong")).status).toBe(401);
  expect(f.app.workspaces.size).toBe(0);
  const [a, b] = await Promise.all([f.login(), f.login()]);
  expect(a.status).toBe(200); expect(b.status).toBe(200);
  expect(f.app.workspaces.size).toBe(1);
  expect(a.data.coreId).toBe(f.owner.coreId);
  expect((await f.api("session", "", { token: a.data.token })).data).toMatchObject({ authenticated: true, coreId: f.owner.coreId });
  const aState = (await f.api("state", a.data.token)).data;
  expect(aState.bots).toEqual([]);
  const child = [...f.app.workspaces.values()][0];
  expect(child.store.key.equals(f.options.key)).toBe(false);
  expect(child.server.listening).toBe(false);
  const childWorkspaceCoreId = String(child.store.get("SELECT core_id FROM workspaces")!.core_id);
  expect(childWorkspaceCoreId).not.toBe(f.owner.coreId);
  expect(aState.sync?.coreId).toBe(f.owner.coreId);
  expect(aState.sync?.workspaceCoreId).toBe(childWorkspaceCoreId);
  expect(f.app.store.get("SELECT subject FROM external_identities")!.subject).toBe("synthetic-owner-uid");
  expect(child.store.get("SELECT subject FROM external_identities")!.subject).toBe("synthetic-other-uid");
  expect((await f.api("state", a.data.token)).data.node.connected).toBe(false);
  expect((await f.api("node", a.data.token, { root: os.tmpdir(), exec: true })).status).toBe(403);
  expect((await f.api("node", f.owner.token, { root: os.tmpdir(), exec: true })).status).toBe(403);
  await f.restart();
  expect((await f.api("state", a.data.token)).status).toBe(200);
  expect((await f.api("state", f.owner.token)).data.bots[0].name).toBe("Original private agent");
  expect((await f.api("auth/status", a.data.token)).data.authenticated).toBe(true);
  expect((await f.api("auth/status", "forged")).data.authenticated).toBe(false);
  for (const session of f.provider.sessions.values()) if (session.subject === "synthetic-other-uid") session.active = false;
  await f.restart();
  expect((await f.api("state", a.data.token)).status).toBe(401);
  expect((await f.api("state", f.owner.token)).status).toBe(200);
});

it("gives a new phone number its own workspace and refuses new accounts beyond the configured limit", async () => {
  const userServiceSecret = randomBytes(32);
  const f = await fixture(undefined, { maxWorkspaces: 1, userServiceSecret, phoneLoginEnabled: true });
  f.provider.state.nexbotSessions = true;
  f.provider.state.coreSecret = userServiceSecret;
  async function phone(account: string) {
    const start = await f.api("auth/start", "", { method: "sms", account, name: "手机" });
    expect(start.status).toBe(200);
    const verified = await f.api("auth/respond", "", { ...start.data, code: f.provider.state.codes.get("+86" + account) });
    if (verified.data.status !== "choose_account") return verified;
    expect(verified.data.token).toBeUndefined();
    expect(f.provider.state.phoneSubjects.has("+86" + account)).toBe(false);
    return f.api("auth/respond", "", { ...verified.data, choice: "register" });
  }
  const first = await phone("13800000001");
  expect(first.status).toBe(200);
  expect(f.app.workspaces.size).toBe(1);
  const child = [...f.app.workspaces.values()][0];
  expect(child.store.get("SELECT subject FROM external_identities")!.subject).toBe("synthetic-phone-0001");
  expect((await f.api("state", first.data.token)).data.bots).toEqual([]);
  const logouts = f.provider.state.logoutCount;
  const second = await phone("13800000002");
  expect(second.status).toBe(503);
  expect(f.provider.state.logoutCount).toBe(logouts + 1);
  expect(f.app.workspaces.size).toBe(1);
  // The same number returns to its workspace; the limit only counts new accounts.
  const again = await phone("13800000001");
  expect(again.status).toBe(200);
  expect((await f.api("session", "", { token: again.data.token })).data).toMatchObject({ authenticated: true });
  expect(f.app.workspaces.size).toBe(1);
});

async function phoneFixture(identityOptions?: { displayName?: string }) {
  const userServiceSecret = randomBytes(32);
  const f = await fixture(undefined, { userServiceSecret, phoneLoginEnabled: true }, identityOptions);
  f.provider.state.nexbotSessions = true;
  f.provider.state.coreSecret = userServiceSecret;
  async function phone(account: string) {
    const start = await f.api("auth/start", "", { method: "sms", account, name: "手机" });
    expect(start.status).toBe(200);
    const verified = await f.api("auth/respond", "", { ...start.data, code: f.provider.state.codes.get("+86" + account) });
    if (verified.data.status !== "choose_account") return verified;
    expect(verified.data.token).toBeUndefined();
    expect(f.provider.state.phoneSubjects.has("+86" + account)).toBe(false);
    return f.api("auth/respond", "", { ...verified.data, choice: "register" });
  }
  return { f, phone };
}

it("deletes an account's workspace in the background and lets the number start over", async () => {
  const { f, phone } = await phoneFixture();
  const first = await phone("13800000003");
  expect(first.status).toBe(200);
  const key = [...f.app.workspaces.keys()][0];
  expect((await f.api("account/delete", first.data.token, { confirm: "DELETE" })).status).toBe(202);
  expect(f.provider.state.deleteCount).toBe(1);
  expect((await f.api("state", first.data.token)).status).toBe(401);
  await vi.waitFor(() => {
    expect(existsSync(path.join(f.root, "account-workspaces", key))).toBe(false);
    expect(readdirSync(path.join(f.root, "deleted-workspaces"))).toEqual([]);
  }, { timeout: 15_000, interval: 100 });
  expect(f.app.workspaces.size).toBe(0);
  expect((await f.api("state", f.owner.token)).status).toBe(200);
  const again = await phone("13800000003");
  expect(again.status).toBe(200);
  expect([...f.app.workspaces.values()][0].store.get("SELECT subject FROM external_identities")!.subject).toBe("synthetic-phone-0003-2");
  expect((await f.api("state", again.data.token)).data.bots).toEqual([]);
});

it("finishes an interrupted confirmed deletion on restart without reopening the workspace", async () => {
  const { f, phone } = await phoneFixture();
  const signedIn = await phone("13800000004");
  const key = [...f.app.workspaces.keys()][0];
  await f.app.close();
  writeFileSync(path.join(f.root, "deleted-workspaces", key + ".json"), JSON.stringify({ key, state: "confirmed", at: Date.now() }));
  await f.restart();
  expect(f.app.workspaces.size).toBe(0);
  await vi.waitFor(() => expect(readdirSync(path.join(f.root, "deleted-workspaces"))).toEqual([]), { timeout: 15_000, interval: 100 });
  expect(existsSync(path.join(f.root, "account-workspaces", key))).toBe(false);
  expect((await f.api("state", signedIn.data.token)).status).toBe(401);
});

it("quarantines unknown, legacy prepared, and corrupt deletion intents without loading or deleting data", async () => {
  const { f, phone } = await phoneFixture();
  await phone("13800000005");
  const key = [...f.app.workspaces.keys()][0];
  for (const rawIntent of [
    JSON.stringify({ key, state: "unknown", at: Date.now() }),
    JSON.stringify({ key, state: "prepared", at: Date.now() }),
    "{truncated",
  ]) {
    await f.app.close();
    writeFileSync(path.join(f.root, "deleted-workspaces", key + ".json"), rawIntent);
    await f.restart();
    expect(f.app.workspaces.size).toBe(0);
    expect(existsSync(path.join(f.root, "account-workspaces", key))).toBe(true);
    expect(existsSync(path.join(f.root, "deleted-workspaces", key + ".json"))).toBe(true);
  }
});

it("isolates actual model messages, memory, connectors and adversarial foreign object IDs", async () => {
  const f = await fixture(), other = (await f.login()).data;
  const original = (await f.api("state", f.owner.token)).data.bots[0];
  const bot = (await f.api("bots", other.token, { name: "Other private agent" })).data;
  expect((await f.api("config", other.token, { provider: "openai", endpoint: f.model.origin + "/v1", model: "fixture", apiKey: "other-private-key" })).status).toBe(200);
  expect(f.app.store.get("SELECT id FROM model_connections")).toBeUndefined();
  const note = (await f.api("memory", other.token, { botId: bot.id, title: "Other note", content: "other-private-content", scope: "bot" })).data;
  expect((await f.api("memory/delete", f.owner.token, { id: note.documentId, version: note.version })).status).toBe(400);
  const connector = (await f.api("connectors/save", other.token, { name: "Other MCP", url: "https://example.test/mcp", transport: "http", token: "other-private-mcp" })).data;
  expect((await f.api("state", f.owner.token)).data.connectors).toEqual([]);
  expect((await f.api("connectors/delete", f.owner.token, { id: connector.id, version: connector.version })).status).toBe(400);
  expect((await f.api("agents/input", other.token, { botId: original.id, text: "attack", clientId: "foreign-input" })).status).toBe(404);
  expect((await f.api("agents/input", f.owner.token, { botId: bot.id, text: "attack", clientId: "foreign-input" })).status).toBe(404);
  f.model.scripts.push({ kind: "openai-text", text: "other-private-reply" });
  const sent = await f.api("agents/input", other.token, { botId: bot.id, text: "other-private-message", clientId: "own-input" });
  expect(sent.status).toBe(202);
  const tenant = [...f.app.workspaces.values()][0];
  await expect.poll(() => tenant.store.get("SELECT status FROM tasks WHERE id=?", sent.data.taskId)?.status, { timeout: 20_000 }).toBe("succeeded");
  expect(JSON.stringify((await f.api("agents/messages?bot=" + bot.id, other.token)).data)).toContain("other-private-reply");
  expect(JSON.stringify((await f.api("agents/messages?bot=" + bot.id, f.owner.token)).data)).not.toContain("other-private");
  expect((await f.api("state", other.token)).data.connectors).toHaveLength(1);
  expect(JSON.stringify((await f.api("state", other.token)).data)).not.toContain("other-private-mcp");
  expect(tenant.store.get("SELECT status FROM memory_documents WHERE id=?", note.documentId)?.status).toBe("active");
});

it("routes cookies and SSE to the correct workspace and does not accept cross-origin login", async () => {
  const f = await fixture(), other = (await f.login()).data;
  await f.api("bots", other.token, { name: "Other visible only here" });
  const response = await fetch(f.app.origin + "/api/state", { headers: { Cookie: "nex=" + other.token } });
  expect((await response.json() as FixtureBody).bots[0].name).toBe("Other visible only here");
  expect((await f.api("auth/start", "", { account: "other@example.test" }, { Origin: "https://attacker.test" })).status).toBe(403);
  expect((await f.api("session", "", { token: other.token }, { Origin: "https://attacker.test" })).status).toBe(403);
  const controller = new AbortController();
  const stream = await fetch(f.app.origin + "/api/events", { headers: { Cookie: "nex=" + other.token }, signal: controller.signal });
  const reader = stream.body!.getReader();
  const first = new TextDecoder().decode((await reader.read()).value);
  const childWorkspaceCoreId = String([...f.app.workspaces.values()][0].store.get("SELECT core_id FROM workspaces")!.core_id);
  expect(first).toContain(`"workspaceCoreId":"${childWorkspaceCoreId}"`);
  expect(first).toContain(`"coreId":"${f.owner.coreId}"`);
  controller.abort(); await reader.cancel().catch(() => {});
});

it("shares one warmed dictation provider with new and restored accounts for the life of the Core", async () => {
  const configured = vi.spyOn(dictationConfiguration, "configuredDictationProvider").mockImplementation(() => ({
    warmup: vi.fn(), open: vi.fn<DictationProvider["open"]>(), close: vi.fn(async () => {}),
  }));
  try {
    const f = await fixture();
    // The fixture first prepares the owner's database in a separate, already-stopped standalone Core.
    expect(configured).toHaveBeenCalledTimes(2);
    const standalone = configured.mock.results[0].value!;
    expect(standalone.warmup).toHaveBeenCalledOnce();
    expect(standalone.close).toHaveBeenCalledOnce();

    const shared = f.app.dictation.provider!;
    expect(shared.warmup).toHaveBeenCalledOnce();
    expect(shared.open).not.toHaveBeenCalled();
    expect((await f.login()).status).toBe(200);
    expect([...f.app.workspaces.values()][0].dictation.provider).toBe(shared);
    expect(configured).toHaveBeenCalledTimes(2);
    expect(shared.warmup).toHaveBeenCalledOnce();
    expect(shared.close).not.toHaveBeenCalled();

    await f.restart();
    const restored = f.app.dictation.provider!;
    expect(shared.close).toHaveBeenCalledOnce();
    expect(restored).not.toBe(shared);
    expect([...f.app.workspaces.values()][0].dictation.provider).toBe(restored);
    expect(restored.warmup).toHaveBeenCalledOnce();
    expect(configured).toHaveBeenCalledTimes(3);
    await Promise.all([f.app.close(), f.app.close()]);
    expect(restored.close).toHaveBeenCalledOnce();
  } finally { configured.mockRestore(); }
});

it("reuses the chat's workspace route for dictation and closes it on logout", async () => {
  const f = await fixture(), other = (await f.login()).data;
  expect((await f.api("state", other.token)).status).toBe(200);
  const primaryQueries = vi.spyOn(f.app.store, "get");
  const socket = new WebSocket(f.app.origin.replace("http:", "ws:") + DICTATION_PATH, {
    headers: { Cookie: "nex=" + other.token, Origin: f.app.origin },
  });
  try {
    await once(socket, "open");
    expect(primaryQueries.mock.calls.some(([sql]) => sql.includes("FROM user_sessions WHERE token_hash=?"))).toBe(false);
    const closed = once(socket, "close");
    expect((await f.api("auth/logout", other.token, {})).status).toBe(200);
    await closed;
  } finally { socket.terminate(); primaryQueries.mockRestore(); }
});

it("keeps device pairing and revocation inside the selected account", async () => {
  const f = await fixture(), other = (await f.login()).data;
  const pair = (await f.api("devices", other.token, { name: "Other private device" })).data;
  const ws = new WebSocket(f.app.origin.replace("http:", "ws:") + "/dcp/v1/connect", { headers: { Authorization: "Bearer " + pair.token } });
  cleanup.push(async () => { ws.terminate(); });
  const bound = new Promise<Record<string, unknown>>((resolve, reject) => { ws.on("message", (raw) => resolve(JSON.parse(String(raw)))); ws.on("error", reject); });
  ws.on("open", () => ws.send(JSON.stringify({ type: "hello", policyVersion: 1, read: false, exec: false, computer: false, identity: { hostname: "synthetic-node", supported: ["device.info"] } })));
  expect((await bound).deviceId).toBe(pair.deviceId);
  expect((await f.api("state", other.token)).data.onlineDevices).toContain(pair.deviceId);
  expect((await f.api("state", f.owner.token)).data.onlineDevices).not.toContain(pair.deviceId);
  await f.api("devices/revoke", f.owner.token, { id: pair.deviceId });
  expect((await f.api("state", other.token)).data.onlineDevices).toContain(pair.deviceId);
  expect((await f.api("clients/revoke", f.owner.token, { sessionId: other.sessionId })).status).toBe(404);
  await f.api("auth/logout", other.token, {});
  expect((await f.api("state", other.token)).status).toBe(401);
  expect((await f.api("state", f.owner.token)).status).toBe(200);
});

it("routes signed GitHub deliveries to the account that created the monitor through atomic tools", async () => {
  const github = await startFakeGithub();
  cleanup.push(() => github.close());
  const f = await fixture(github.origin);
  const token = (await f.login()).data.token;
  const bot = (await f.api("bots", token, { name: "接收 PR" })).data;
  expect((await f.api("connectors/save", token, { provider: "github", token: "synthetic-hook-test" })).status).toBe(200);
  const child = [...f.app.workspaces.values()][0];
  const c = child.connectors.list()[0];
  const repo = "example/nexbot";
  async function call(tool: string, parameters: Record<string, unknown>) {
    const result = await child.connectors.execute({ bot_id: bot.id, task_id: "fixture" }, {
      action: "connector.call", connectorId: c.id, connectorVersion: c.version, tool, parameters,
    }, async () => {});
    return JSON.parse((result as { text: string }).text);
  }
  const { monitorId } = await call("monitor.create", { repo });
  expect(await call("monitor.create", { repo })).toEqual({ created: false, monitorId });
  expect(await call("monitor.list", { repo })).toMatchObject([{ id: monitorId, botId: bot.id }]);
  expect(await call("github.webhook.list", { repo })).toMatchObject({ items: [] });
  await expect(call("github.webhook.create", { repo: "other/repo", monitorId, events: ["pull_request"] })).rejects.toThrow();
  expect(await call("github.webhook.create", { repo, monitorId, events: ["pull_request"] })).toEqual({ hookId: 1 });
  const listed = await call("github.webhook.list", { repo });
  expect(listed.items).toEqual([{ hookId: 1, active: true, events: ["pull_request"], monitorId }]);
  const { url, secret } = github.hooks[0].config;
  expect(url).toBe("https://nex.example.test/hooks/github/" + monitorId);
  expect(await call("github.webhook.ping", { repo, hookId: 1 })).toMatchObject({ requested: true });
  expect(await call("monitor.deliveries", { monitorId })).toEqual([]);
  const post = async (event: string, payload: object, key = secret) => {
    const body = JSON.stringify({ repository: { full_name: repo }, ...payload });
    return fetch(f.app.origin + new URL(url).pathname, { method: "POST", body, headers: {
      "Content-Type": "application/json", "X-GitHub-Event": event, "X-GitHub-Delivery": event, "X-GitHub-Hook-ID": "1",
      "X-Hub-Signature-256": "sha256=" + createHmac("sha256", key).update(body).digest("hex"),
    } });
  };
  expect((await post("ping", {}, "wrong")).status).toBe(401);
  expect((await post("ping", {})).status).toBe(202);
  const pr = { action: "opened", pull_request: { number: 19, title: "atomic PR", head: { ref: "branch" } } };
  for (let i = 0; i < 2; i++) expect((await post("pull_request", pr)).status).toBe(202);
  const records = await call("monitor.deliveries", { monitorId });
  expect(records.map((r: { kind: string }) => r.kind).sort()).toEqual(["pr_opened", "webhook.ping", "webhook.pull_request"]);
  expect(JSON.stringify(records)).not.toContain(secret);
  const sql = "SELECT content FROM agent_messages WHERE content LIKE '%atomic PR%'";
  expect(child.store.all(sql)).toHaveLength(1);
  expect(f.app.store.all(sql)).toHaveLength(0);
});

it("routes anonymous registration to primary even with a child workspace cookie and provisions only on later login", async () => {
  const f = await fixture();
  f.provider.state.nexbotSessions = true;
  const other = (await f.login()).data;
  expect(f.app.workspaces.size).toBe(1);

  const codeResponse = await fetch(f.app.origin + "/api/auth/register/code", {
    method: "POST",
    headers: { "Content-Type": "application/json", Cookie: "nex=" + other.token },
    body: JSON.stringify({ email: "brandnew@example.test" }),
  });
  expect(codeResponse.status).toBe(202);
  expect(codeResponse.headers.get("set-cookie")).toBeNull();
  expect(await codeResponse.json()).toEqual({ status: "accepted" });

  const code = f.provider.state.registerCodes.get("brandnew@example.test");
  expect(code).toMatch(/^[0-9]{6}$/);

  const registerResponse = await fetch(f.app.origin + "/api/auth/register", {
    method: "POST",
    headers: { "Content-Type": "application/json", Cookie: "nex=" + other.token },
    body: JSON.stringify({ email: "brandnew@example.test", displayName: "新账号", code, password: "brand-new-password" }),
  });
  expect(registerResponse.status).toBe(201);
  expect(registerResponse.headers.get("set-cookie")).toBeNull();
  expect(await registerResponse.json()).toEqual({ status: "registered" });
  expect(f.provider.state.registerRequests.every((entry) => entry.cookie === undefined && entry.csrf === undefined)).toBe(true);
  // Registration itself never opens a workspace or auto-signs in.
  expect(f.app.workspaces.size).toBe(1);

  // Signing in later with the newly registered account provisions its isolated workspace.
  const signedIn = await f.login("brandnew@example.test", "brand-new-password");
  expect(signedIn.status).toBe(200);
  expect(f.app.workspaces.size).toBe(2);
  expect((await f.api("state", signedIn.data.token)).data.bots).toEqual([]);
});

it("supports email/continue and register autoLogin with deferred nickname onboarding and quota-free initial nickname", async () => {
  const coreSecret = randomBytes(32);
  const f = await fixture(undefined, { userServiceSecret: coreSecret });
  f.provider.state.coreSecret = coreSecret;
  f.provider.state.nexbotSessions = true;
  const other = (await f.login()).data;
  expect(f.app.workspaces.size).toBe(1);
  // Existing account never requires nickname onboarding.
  expect((await f.api("auth/status", other.token)).data.account).toMatchObject({ needsNickname: false });
  expect((await f.api("auth/status", other.token)).data.account).not.toHaveProperty("suggestedNickname");

  // Unauthenticated email/continue routes to primary even when a child cookie is present.
  const existingCont = await fetch(f.app.origin + "/api/auth/email/continue", {
    method: "POST",
    headers: { "Content-Type": "application/json", Cookie: "nex=" + other.token },
    body: JSON.stringify({ email: "other@example.test" }),
  });
  expect(existingCont.status).toBe(200);
  expect(await existingCont.json()).toEqual({ status: "login", email: "other@example.test" });

  const newEmail = "autologin@example.test";
  const newCont = await fetch(f.app.origin + "/api/auth/email/continue", {
    method: "POST",
    headers: { "Content-Type": "application/json", Cookie: "nex=" + other.token },
    body: JSON.stringify({ email: newEmail }),
  });
  expect(newCont.status).toBe(200);
  expect(await newCont.json()).toEqual({ status: "register", email: newEmail, resendAfterSeconds: 60 });
  const code = f.provider.state.registerCodes.get(newEmail);
  expect(code).toMatch(/^[0-9]{6}$/);

  const regRes = await fetch(f.app.origin + "/api/auth/register", {
    method: "POST",
    headers: { "Content-Type": "application/json", Cookie: "nex=" + other.token },
    body: JSON.stringify({
      email: newEmail,
      code,
      password: "auto-login-password",
      passwordConfirm: "auto-login-password",
      autoLogin: true,
      name: "新设备",
      clientInstanceId: "a1234567-1234-4234-8234-123456789012",
    }),
  });
  expect(regRes.status).toBe(201);
  expect(regRes.headers.get("set-cookie")).toMatch(/^nex=/);
  const regBody = await regRes.json() as FixtureBody;
  expect(regBody).toMatchObject({ status: "registered", needsNickname: true, coreId: f.owner.coreId, protocol: "native-v1" });
  expect(regBody.token).toBeTruthy();
  expect(f.app.workspaces.size).toBe(2);

  // /api/auth/status reflects needsNickname: true without pre-filling email prefix as suggestedNickname.
  const statusBefore = (await f.api("auth/status", regBody.token)).data;
  expect(statusBefore.authenticated).toBe(true);
  expect(statusBefore.account).toMatchObject({ needsNickname: true, nicknameIsCustom: false });
  expect(statusBefore.account).not.toHaveProperty("suggestedNickname");

  // Completing the initial nickname does not consume the 3/month quota.
  const nick = await f.api("user/nickname", regBody.token, { nickname: "林舟" });
  expect(nick.status).toBe(200);
  expect(nick.data).toMatchObject({
    nickname: "林舟",
    isCustom: true,
    needsNickname: false,
    quota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
  });
  expect((await f.api("auth/status", regBody.token)).data.account).toMatchObject({
    nickname: "林舟",
    nicknameIsCustom: true,
    needsNickname: false,
  });
});

it("degrades gracefully with autoLoginFailed when post-register login or workspace provisioning fails", async () => {
  const coreSecret = randomBytes(32);
  const f = await fixture(undefined, { maxWorkspaces: 1, userServiceSecret: coreSecret });
  f.provider.state.coreSecret = coreSecret;
  f.provider.state.nexbotSessions = true;

  // 1. Upstream login fails right after register succeeds.
  const email1 = "fail-login@example.test";
  await f.api("auth/email/continue", "", { email: email1 });
  const code1 = f.provider.state.registerCodes.get(email1);
  f.provider.state.failNextLogin = true;
  const reg1 = await fetch(f.app.origin + "/api/auth/register", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email: email1, code: code1, password: "valid-password-1", passwordConfirm: "valid-password-1", autoLogin: true }),
  });
  expect(reg1.status).toBe(201);
  expect(reg1.headers.get("set-cookie")).toBeNull();
  expect(await reg1.json()).toEqual({ status: "registered", autoLoginFailed: true });
  // Account was created and can immediately sign in with password.
  const manual = await f.login(email1, "valid-password-1");
  expect(manual.status).toBe(200);
  expect(f.app.workspaces.size).toBe(1);

  // 2. Workspace limit reached during autoLogin -> revokes upstream session and returns autoLoginFailed.
  const email2 = "fail-cap@example.test";
  await f.api("auth/email/continue", "", { email: email2 });
  const code2 = f.provider.state.registerCodes.get(email2);
  const logoutsBefore = f.provider.state.logoutCount;
  const reg2 = await fetch(f.app.origin + "/api/auth/register", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email: email2, code: code2, password: "valid-password-2", passwordConfirm: "valid-password-2", autoLogin: true }),
  });
  expect(reg2.status).toBe(201);
  expect(reg2.headers.get("set-cookie")).toBeNull();
  expect(await reg2.json()).toEqual({ status: "registered", autoLoginFailed: true });
  expect(f.provider.state.logoutCount).toBe(logoutsBefore + 1);
  expect(f.app.workspaces.size).toBe(1);
});

it("marks needsNickname with suggestedNickname on new choice=register accounts and allows confirming the same name quota-free", async () => {
  const { f, phone } = await phoneFixture({ displayName: "Alex" });
  const first = await phone("13800000009");
  expect(first.status).toBe(200);

  const status = (await f.api("auth/status", first.data.token)).data;
  expect(status.account).toMatchObject({
    nickname: "Alex",
    nicknameIsCustom: false,
    needsNickname: true,
    suggestedNickname: "Alex",
  });

  // Accepting the pre-filled suggested name still persists users.nickname and clears onboarding without consuming quota.
  const confirm = await f.api("user/nickname", first.data.token, { nickname: "Alex" });
  expect(confirm.status).toBe(200);
  expect(confirm.data).toMatchObject({
    nickname: "Alex",
    isCustom: true,
    needsNickname: false,
    quota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
  });
  expect(confirm.data).not.toHaveProperty("suggestedNickname");
});
