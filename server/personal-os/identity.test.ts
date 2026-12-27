import { mkdtempSync, rmSync, readFileSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import { once } from "node:events";
import { request as httpRequest } from "node:http";
import path from "node:path";
import os from "node:os";
import { afterEach, describe, expect, it, vi } from "vitest";
import { WebSocket } from "ws";
import { createPersonalApp, type AppOptions } from "./index.ts";
import { DICTATION_PATH } from "../../shared/dictation.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
import { SESSION_MAX_MS } from "./identity.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
import { NEX_USER_ORIGIN } from "./identity-provider.ts";

const fixtures: Array<{ app: Awaited<ReturnType<typeof createPersonalApp>>; provider: Awaited<ReturnType<typeof startFakeIdentity>>; root: string; key: Buffer }> = [];
afterEach(async () => {
  vi.restoreAllMocks();
  for (const f of fixtures.splice(0)) { await f.app.close(); await f.provider.close(); if (path.dirname(f.root) === os.tmpdir() && path.basename(f.root).startsWith("nex-login-fixture-")) rmSync(f.root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); }
});
async function fixture(extra: Pick<AppOptions, "trustProxy" | "dictationProvider" | "userServiceSecret" | "publicOrigin" | "phoneLoginEnabled"> = {}) {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-login-fixture-")), provider = await startFakeIdentity(), key = randomBytes(32);
  provider.state.nexbotSessions = true;
  provider.state.maxAge = 120 * 86400;
  const app = await createPersonalApp({ dir: root, key, token: "synthetic-bootstrap", memoryRuntime: false, identity: { fixtureOrigin: provider.origin }, ...extra });
  const f = { app, provider, root, key }; fixtures.push(f); return f;
}
// Public proxy fixtures cannot claim loopback bootstrap over HTTP. Initialize
// the synthetic owner through the same service entry used at Core startup.
async function initializePublicFixture(app: Awaited<ReturnType<typeof createPersonalApp>>, client = {}) {
  const operator = app.store.get("SELECT * FROM user_sessions WHERE id=?", app.store.session);
  const challenge = app.identity!.start({ account: "owner@example.test", name: "合成设备", ...client }, operator);
  return app.identity!.respond({ ...challenge, password: " synthetic password " }, operator);
}
const postRaw = (
  app: Awaited<ReturnType<typeof createPersonalApp>>,
  route: string,
  data: unknown,
  headers: Record<string, string> = {},
) => new Promise<{ status: number; body: Record<string, unknown>; setCookie: string[] | undefined }>((resolve, reject) => {
  const payload = JSON.stringify(data);
  const target = new URL(app.origin + "/api/" + route);
  const req = httpRequest(
    {
      hostname: target.hostname,
      port: target.port,
      path: target.pathname,
      method: "POST",
      headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(payload), ...headers },
    },
    (res) => {
      const chunks: Buffer[] = [];
      res.on("data", (chunk: Buffer) => chunks.push(chunk));
      res.on("end", () => {
        try {
          resolve({
            status: res.statusCode ?? 0,
            body: JSON.parse(Buffer.concat(chunks).toString("utf8")) as Record<string, unknown>,
            setCookie: res.headers["set-cookie"],
          });
        } catch {
          resolve({ status: res.statusCode ?? 0, body: {}, setCookie: res.headers["set-cookie"] });
        }
      });
    },
  );
  req.on("error", reject);
  req.end(payload);
});

async function request(app: Awaited<ReturnType<typeof createPersonalApp>>, route: string, data?: unknown, headers: Record<string, string> = {}) {
  const response = await fetch(app.origin + "/api/" + route, { headers: { ...headers, ...(data === undefined ? {} : { "Content-Type": "application/json" }) }, ...(data === undefined ? {} : { method: "POST", body: JSON.stringify(data) }) });
  const result = await response.json() as { token: string; sessionId: string; coreId: string; expiresAt: number; transactionId: string; bindingToken: string; stepId: string; taskId: string };
  const cookie = response.headers.get("set-cookie");
  return { status: response.status, body: result, cookie: cookie?.split(";", 1)[0], maxAge: Number(cookie?.match(/Max-Age=(\d+)/)?.[1]) };
}
async function bootstrap(app: Awaited<ReturnType<typeof createPersonalApp>>) { const result = await request(app, "session", { token: "synthetic-bootstrap" }); return { Cookie: result.cookie! }; }
async function login(app: Awaited<ReturnType<typeof createPersonalApp>>, headers: Record<string, string> = {}, account = "owner@example.test", password = " synthetic password ", client?: { name?: string; clientInstanceId: string }) {
  const start = await request(app, "auth/start", { account, name: "合成设备", ...client }, headers);
  if (start.status !== 200) return start;
  return request(app, "auth/respond", { ...start.body, password }, headers);
}
function staleCache() { const real = performance.now(); vi.spyOn(performance, "now").mockReturnValue(real + 61_000); }

describe("mandatory built-in account login", () => {
  it("uses the production issuer by default and blocks bootstrap/invite tokens from business APIs", async () => {
    const f = await fixture();
    await f.app.close(); f.app = await createPersonalApp({ dir: path.join(f.root, "production"), key: f.key, token: "synthetic-bootstrap", memoryRuntime: false });
    expect((await request(f.app, "client/identity")).body).toMatchObject({ loginRequired: true, loginMethods: ["password"], provider: { baseUrl: NEX_USER_ORIGIN } });
    expect((await request(f.app, "state", undefined, { Authorization: "Bearer synthetic-bootstrap" })).status).toBe(401);
    expect((await request(f.app, "bots", { name: "禁止" }, await bootstrap(f.app))).status).toBe(401);
    expect((await request(f.app, "client/login", { code: "legacy", name: "old" })).status).toBe(410);
  });
  it("requires a private local bootstrap for first owner association, keeps existing data, then supports separate client sessions", async () => {
    const { app } = await fixture();
    const bot = app.store.createBot("现有联系人"), coreId = app.store.get("SELECT core_id FROM workspaces")!.core_id;
    expect((await login(app)).status).toBe(403);
    const owner = await login(app, await bootstrap(app)); expect(owner.status).toBe(200);
    const client = await login(app); expect(client.status).toBe(200); expect(client.body.sessionId).not.toBe(owner.body.sessionId);
    expect(app.store.get("SELECT id FROM bots WHERE id=?", bot)).toBeTruthy(); expect(owner.body.coreId).toBe(coreId);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${client.body.token}` })).status).toBe(200);
    expect(app.store.get("SELECT COUNT(*) n FROM external_identities")!.n).toBe(1);
    expect(app.store.get("SELECT protocol FROM user_sessions WHERE id=?", owner.body.sessionId)!.protocol).toBe("native-v1");
    expect(owner.body.expiresAt - Date.now()).toBeLessThanOrEqual(SESSION_MAX_MS);
    expect(owner.body.expiresAt - Date.now()).toBeGreaterThan(SESSION_MAX_MS - 60_000);
    expect(owner.maxAge).toBeGreaterThanOrEqual(30 * 86400 - 2);
    expect(owner.maxAge).toBeLessThanOrEqual(30 * 86400);
  });
  it("retains the older issuer's expiration when the NexBot-specific endpoint is unavailable", async () => {
    const { app, provider } = await fixture();
    provider.state.nexbotSessions = false;
    provider.state.maxAge = 7 * 86400;
    const owner = await login(app, await bootstrap(app));
    expect(owner.status).toBe(200);
    expect(owner.maxAge).toBeLessThanOrEqual(7 * 86400);
    const headers = { Authorization: `Bearer ${owner.body.token}` };
    staleCache();
    expect((await request(app, "auth/status", undefined, headers)).body).toMatchObject({ authenticated: true });
    expect((await request(app, "auth/logout", {}, headers)).status).toBe(200);
    expect(provider.state.logoutCount).toBe(1);
  });
  it("binds identity by immutable subject and rejects another account without replacing the owner", async () => {
    const { app, provider } = await fixture(); await login(app, await bootstrap(app));
    const result = await login(app, {}, "other@example.test"); expect(result.status).toBe(403);
    expect(app.store.get("SELECT subject FROM external_identities")!.subject).toBe("synthetic-owner-uid");
    expect([...provider.sessions.values()].filter((s) => s.subject === "synthetic-other-uid" && s.active)).toHaveLength(0);
  });
  it("replaces the previous login for the same installation while preserving same-name and legacy logins", async () => {
    const { app } = await fixture();
    const legacy = await login(app, await bootstrap(app));
    const client = { clientInstanceId: "a1234567-1234-4234-8234-123456789012" };
    const first = await login(app, {}, undefined, undefined, client);
    const other = await login(app, {}, undefined, undefined, { clientInstanceId: "b1234567-1234-4234-8234-123456789012" });
    const bearer = (token: string) => ({ Authorization: `Bearer ${token}` });
    expect((await login(app, {}, undefined, "wrong", client)).status).toBe(401);
    expect((await request(app, "auth/status", undefined, bearer(first.body.token))).body).toMatchObject({ authenticated: true });

    const next = await login(app, {}, undefined, undefined, { ...client, name: "重命名设备" });
    expect(next.status).toBe(200);
    expect(next.body.sessionId).not.toBe(first.body.sessionId);
    expect((await request(app, "state", undefined, bearer(first.body.token))).status).toBe(401);
    expect((await request(app, "state", undefined, bearer(other.body.token))).status).toBe(200);

    const result = await request(app, "clients", undefined, bearer(next.body.token));
    expect(result.body).toMatchObject({ currentSessionId: next.body.sessionId });
    const { sessions } = result.body as unknown as { sessions: Array<{ session_id: string; name: string }> };
    expect(sessions.map((session) => session.session_id)).toEqual(expect.arrayContaining([legacy.body.sessionId, other.body.sessionId, next.body.sessionId]));
    expect(sessions).toHaveLength(3);
    expect(sessions).toContainEqual(expect.objectContaining({ session_id: next.body.sessionId, name: "重命名设备" }));
    expect(sessions.every((session) => !("client_instance_hash" in session))).toBe(true);
  });
  it("consumes failed attempts and forbids challenge replay or forged binding without calling upstream", async () => {
    const { app, provider } = await fixture(), headers = await bootstrap(app);
    const transaction = (await request(app, "auth/start", { account: "owner@example.test" }, headers)).body;
    expect((await request(app, "auth/respond", { ...transaction, bindingToken: "forged", password: "x" }, headers)).status).toBe(401);
    expect(provider.state.loginCount).toBe(0);
    expect((await request(app, "auth/respond", { ...transaction, password: "wrong" }, headers)).status).toBe(401);
    expect((await request(app, "auth/respond", { ...transaction, password: " synthetic password " }, headers)).status).toBe(401);
    expect(provider.state.loginCount).toBe(1);
  });
  it("caps local expiry by upstream expiry and encrypts upstream cookies; never persists passwords", async () => {
    const { app, provider, root } = await fixture(); provider.state.maxAge = 60;
    const owner = await login(app, await bootstrap(app)); expect(owner.status).toBe(200);
    expect(owner.body.expiresAt - Date.now()).toBeLessThanOrEqual(60_000);
    const secret = app.store.get("SELECT ciphertext FROM secrets WHERE id=?", `identity-session:${owner.body.sessionId}`)!;
    const upstream = JSON.parse(app.store.decrypt(String(secret.ciphertext)));
    expect(String(secret.ciphertext)).not.toContain(upstream.cookie);
    for (const file of ["core.db", "core.db-wal"]) { try { const bytes = readFileSync(path.join(root, file)); expect(bytes.includes(Buffer.from(" synthetic password "))).toBe(false); expect(bytes.includes(Buffer.from(upstream.cookie))).toBe(false); } catch (e) { if ((e as NodeJS.ErrnoException).code !== "ENOENT") throw e; } }
    vi.spyOn(Date, "now").mockReturnValue(owner.body.expiresAt + 1);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${owner.body.token}` })).status).toBe(401);
  });
  it("revalidates after the 60-second bound and fails closed during upstream outage", async () => {
    const { app, provider } = await fixture(); const owner = await login(app, await bootstrap(app));
    provider.state.status = 503; staleCache();
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${owner.body.token}` })).status).toBe(503);
    expect(app.store.get("SELECT revoked_at FROM user_sessions WHERE id=?", owner.body.sessionId)!.revoked_at).toBeNull();
    provider.state.status = 401;
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${owner.body.token}` })).status).toBe(401);
    expect(app.store.get("SELECT revoked_at FROM user_sessions WHERE id=?", owner.body.sessionId)!.revoked_at).not.toBeNull();
  });
  it("dictates with an existing chat session during an account service outage and stops on revocation", async () => {
    const close = vi.fn();
    const { app, provider } = await fixture({ dictationProvider: { open(events) {
      queueMicrotask(() => events.ready());
      return { write: () => events.transcript("测试", false), finish: () => events.transcript("测试", true), close };
    } } });
    const owner = await login(app, await bootstrap(app));
    const headers = { Authorization: `Bearer ${owner.body.token}` };
    provider.state.status = 503;
    staleCache();
    const authenticate = vi.spyOn(app.identity!, "authenticate");
    const url = app.origin.replace("http:", "ws:") + DICTATION_PATH;
    const socket = new WebSocket(url, { headers });
    try {
      await once(socket, "open");
      const ready = once(socket, "message");
      socket.send(JSON.stringify({ type: "start", version: 1 }));
      expect(JSON.parse(String((await ready)[0]))).toEqual({ type: "ready" });
      expect(authenticate).not.toHaveBeenCalled();

      expect((await request(app, "state", undefined, headers)).status).toBe(503);
      const interim = once(socket, "message");
      socket.send(Buffer.alloc(2));
      expect(JSON.parse(String((await interim)[0]))).toEqual({ type: "transcript", text: "测试", final: false });

      provider.state.status = 401;
      const revoked = once(socket, "message");
      expect((await request(app, "state", undefined, headers)).status).toBe(401);
      expect(JSON.parse(String((await revoked)[0]))).toEqual({ type: "error", code: "unauthorized" });
      expect(close).toHaveBeenCalledOnce();
      await expect(once(new WebSocket(url, { headers }), "open")).rejects.toThrow(/401/);
    } finally { socket.terminate(); }
  });

  it("disconnects live clients for an identity outage without revoking the login", async () => {
    const { app, provider } = await fixture();
    const owner = await login(app, await bootstrap(app));
    const headers = { Authorization: `Bearer ${owner.body.token}` };
    const feed = await fetch(app.origin + "/api/events", { headers, signal: AbortSignal.timeout(22_000) });
    expect(feed.status).toBe(200);
    const readFeed = feed.text();
    const socket = new WebSocket(app.origin.replace("http:", "ws:") + "/api/cli-agents/stream", { headers });
    const closed = new Promise<number>(resolve => socket.once("close", resolve));
    try {
      await new Promise<void>((resolve, reject) => { socket.once("open", resolve); socket.once("error", reject); });
      provider.state.status = 503;
      staleCache();
      expect((await request(app, "state", undefined, headers)).status).toBe(503);
      expect(await closed).toBe(1013);
      expect(await readFeed).not.toContain("event: revoked");

      provider.state.status = 200;
      expect((await request(app, "auth/status", undefined, headers)).body).toMatchObject({ authenticated: true, sessionId: owner.body.sessionId });
      const restored = await fetch(app.origin + "/api/events", { headers, signal: AbortSignal.timeout(5_000) });
      provider.state.status = 401;
      staleCache();
      expect((await request(app, "state", undefined, headers)).status).toBe(401);
      app.changed();
      expect(await restored.text()).toContain("event: revoked");
    } finally {
      socket.terminate();
    }
  }, 30_000);

  it("keeps the device name in account status after the upstream revalidation window", async () => {
    const { app } = await fixture(); const owner = await login(app, await bootstrap(app));
    const headers = { Authorization: `Bearer ${owner.body.token}` };
    expect(((await request(app, "auth/status", undefined, headers)).body as { account?: { deviceName?: string } }).account?.deviceName).toBe("合成设备");
    staleCache();
    expect(((await request(app, "auth/status", undefined, headers)).body as { account?: { deviceName?: string } }).account?.deviceName).toBe("合成设备");
  });
  it("rate-limits and applies the HTTPS rule per forwarded client only when the proxy is trusted", async () => {
    const trusted = await fixture({ trustProxy: true });
    const start = (app: typeof trusted.app, ip: string) => request(app, "auth/start", { account: "owner@example.test", name: "合成设备" }, { "X-Forwarded-For": `198.51.100.1, ${ip}` });
    expect((await start(trusted.app, "203.0.113.9")).status).toBe(426);
    for (let attempt = 0; attempt < 20; attempt++) expect((await start(trusted.app, "10.0.0.1")).status).not.toBe(429);
    expect((await start(trusted.app, "10.0.0.1")).status).toBe(429);
    expect((await start(trusted.app, "10.0.0.2")).status).not.toBe(429);

    // Without trustProxy: direct loopback without proxy headers stays local, while untrusted proxy headers
    // (including an empty header value) over HTTP must be rejected with 426 and bucketed together under "unknown".
    const postRaw = (app: typeof trusted.app, data: unknown, headers: Record<string, string>) => new Promise<{ status: number; body: Record<string, unknown> }>((resolve, reject) => {
      const payload = JSON.stringify(data);
      const target = new URL(app.origin + "/api/auth/start");
      const req = httpRequest(
        { hostname: target.hostname, port: target.port, path: target.pathname, method: "POST", headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(payload), ...headers } },
        (res) => {
          const chunks: Buffer[] = [];
          res.on("data", (chunk: Buffer) => chunks.push(chunk));
          res.on("end", () => {
            try { resolve({ status: res.statusCode ?? 0, body: JSON.parse(Buffer.concat(chunks).toString("utf8")) as Record<string, unknown> }); }
            catch { resolve({ status: res.statusCode ?? 0, body: {} }); }
          });
        },
      );
      req.on("error", reject);
      req.end(payload);
    });
    const untrusted = await fixture();
    expect((await request(untrusted.app, "auth/start", { account: "owner@example.test", name: "合成设备" })).status).not.toBe(426);
    expect((await postRaw(untrusted.app, { account: "owner@example.test", name: "合成设备" }, { "X-Forwarded-For": "" })).status).toBe(426);
    expect((await start(untrusted.app, "203.0.113.9")).status).toBe(426);
    for (let attempt = 0; attempt < 18; attempt++) expect((await start(untrusted.app, `10.0.1.${attempt}`)).status).toBe(426);
    expect((await start(untrusted.app, "10.0.2.1")).status).toBe(429);

    // With a publicOrigin and missing trusted client IP (public Host + trustProxy=false):
    // Core must never attest "127.0.0.1" to the user center and must rate-limit in the "unknown" bucket.
    const secret = randomBytes(32);
    const pub = await fixture({ publicOrigin: "https://bot.example.test", userServiceSecret: secret, phoneLoginEnabled: true });
    Object.assign(pub.provider.state, { coreSecret: secret, phone: true, nexbotSessions: true });
    expect((await login(pub.app, await bootstrap(pub.app))).status).toBe(200);
    pub.provider.state.attestations.length = 0;
    for (let attempt = 0; attempt < 20; attempt++) {
      const res = await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test" });
      expect(res.status).toBe(503);
    }
    expect(pub.provider.state.attestations).toEqual([]);
    expect((await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test" })).status).toBe(429);
    // Direct local loopback uses its own bucket and is unaffected by the saturated "unknown" bucket.
    expect((await request(pub.app, "auth/start", { account: "owner@example.test", name: "本机设备" })).status).toBe(200);

    // With trustProxy=true and publicOrigin: a trusted proxy header supplying a loopback IP (127.0.0.1 / ::1)
    // or an empty header value must also be rejected as untrusted (never attested, bucketed under "unknown"),
    // while a valid public forwarded IP is attested normally.
    await pub.app.close();
    pub.app = await createPersonalApp({
      dir: pub.root, key: pub.key, token: "synthetic-bootstrap", memoryRuntime: false,
      identity: { fixtureOrigin: pub.provider.origin }, publicOrigin: "https://bot.example.test", trustProxy: true, userServiceSecret: secret, phoneLoginEnabled: true,
    });
    pub.provider.state.attestations.length = 0;
    expect((await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test", "X-Forwarded-For": "127.0.0.1" })).status).toBe(503);
    expect((await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test", "X-Forwarded-For": "::1" })).status).toBe(503);
    expect((await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test", "X-Forwarded-For": "" })).status).toBe(503);
    for (let attempt = 0; attempt < 17; attempt++) {
      expect((await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test", "X-Forwarded-For": "127.0.0.1" })).status).toBe(503);
    }
    expect(pub.provider.state.attestations).toEqual([]);
    expect((await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test", "X-Forwarded-For": "127.0.0.1" })).status).toBe(429);
    const validForwarded = await postRaw(pub.app, { method: "sms", account: "13800000001", name: "远程设备" }, { Host: "bot.example.test", "X-Forwarded-For": "203.0.113.42" });
    expect(validForwarded.status).toBe(200);
    expect(pub.provider.state.attestations.at(-1)).toEqual({ route: "/v1/nexbot/sms/code", ip: "203.0.113.42" });
  });
  it("locally revokes logout even if upstream is down, and leaves the other device logged in", async () => {
    const { app, provider } = await fixture(); const first = await login(app, await bootstrap(app)), second = await login(app);
    provider.state.logoutStatus = 503;
    expect((await request(app, "auth/logout", {}, { Authorization: `Bearer ${first.body.token}` })).status).toBe(200);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${first.body.token}` })).status).toBe(401);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${second.body.token}` })).status).toBe(200);
    expect(app.store.get("SELECT attempts FROM identity_revocations WHERE session_id=?", first.body.sessionId)!.attempts).toBe(1);
    provider.state.logoutStatus = 204; app.store.run("UPDATE identity_revocations SET next_attempt_at=0"); await app.identity!.retryRevocations();
    expect(app.store.get("SELECT session_id FROM identity_revocations WHERE session_id=?", first.body.sessionId)).toBeUndefined();
    expect(app.store.get("SELECT id FROM secrets WHERE id=?", `identity-session:${first.body.sessionId}`)).toBeUndefined();
  });
  it("extends a session without a password, rotates its token, and audits the extension", async () => {
    const { app } = await fixture(), owner = await login(app, await bootstrap(app));
    const refreshed = await request(app, "auth/refresh", {}, { Authorization: `Bearer ${owner.body.token}` });
    expect(refreshed.status).toBe(200);
    expect(refreshed.body.sessionId).toBe(owner.body.sessionId);
    expect(refreshed.body.coreId).toBe(owner.body.coreId);
    expect(refreshed.body.token).not.toBe(owner.body.token);
    expect(refreshed.body.expiresAt - Date.now()).toBeLessThanOrEqual(SESSION_MAX_MS);
    // The rotated token is the only live one: a copy taken before the refresh stops working.
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${owner.body.token}` })).status).toBe(401);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${refreshed.body.token}` })).status).toBe(200);
    expect(((await request(app, "auth/status", undefined, { Authorization: `Bearer ${refreshed.body.token}` })).body as { account?: { deviceName?: string } }).account?.deviceName).toBe("合成设备");
    expect(app.store.get("SELECT action FROM audit_records WHERE action='identity.refresh' AND entity_id=?", owner.body.sessionId)!.action).toBe("identity.refresh");
  });
  it("keeps the live token intact when refresh is within 30 minutes of an unextendable upstream expiry", async () => {
    const { app, provider } = await fixture();
    provider.state.nexbotSessions = false;
    provider.state.maxAge = 7 * 86400;
    const owner = await login(app, await bootstrap(app));
    expect(owner.status).toBe(200);
    // Simulate entering the final 15 minutes before upstream expiry without being able to extend.
    vi.spyOn(Date, "now").mockReturnValue(owner.body.expiresAt - 15 * 60_000);
    const refreshed = await request(app, "auth/refresh", {}, { Authorization: `Bearer ${owner.body.token}` });
    expect(refreshed.status).toBe(200);
    expect(refreshed.body.token).toBe(owner.body.token);
    expect(refreshed.body.expiresAt).toBe(owner.body.expiresAt);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${owner.body.token}` })).status).toBe(200);
  });
  it("refuses to extend a logged-out, revoked or expired session and fails closed during an outage", async () => {
    const { app, provider } = await fixture();
    const first = await login(app, await bootstrap(app));
    expect((await request(app, "auth/logout", {}, { Authorization: `Bearer ${first.body.token}` })).status).toBe(200);
    expect((await request(app, "auth/refresh", {}, { Authorization: `Bearer ${first.body.token}` })).status).toBe(401);

    const second = await login(app);
    provider.state.status = 401; staleCache();
    expect((await request(app, "auth/refresh", {}, { Authorization: `Bearer ${second.body.token}` })).status).toBe(401);
    expect(app.store.get("SELECT revoked_at FROM user_sessions WHERE id=?", second.body.sessionId)!.revoked_at).not.toBeNull();

    vi.restoreAllMocks(); provider.state.status = 200;
    const third = await login(app);
    provider.state.status = 503; staleCache();
    expect((await request(app, "auth/refresh", {}, { Authorization: `Bearer ${third.body.token}` })).status).toBe(503);
    expect(app.store.get("SELECT revoked_at FROM user_sessions WHERE id=?", third.body.sessionId)!.revoked_at).toBeNull();

    vi.restoreAllMocks(); provider.state.status = 200;
    const fourth = await login(app);
    vi.spyOn(Date, "now").mockReturnValue(fourth.body.expiresAt + 1);
    expect((await request(app, "auth/refresh", {}, { Authorization: `Bearer ${fourth.body.token}` })).status).toBe(401);
  });
  it("rechecks a partially uploaded mutation after logout before writing any data", async () => {
    const { app } = await fixture(), owner = await login(app, await bootstrap(app));
    const body = JSON.stringify({ name: "禁止晚到写入" });
    let finish: (() => void) | undefined;
    const pending = new Promise<number | undefined>((resolve, reject) => {
      const req = httpRequest(app.origin + "/api/bots", { method: "POST", headers: { Authorization: `Bearer ${owner.body.token}`, "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) } }, (res) => { res.resume(); res.once("end", () => resolve(res.statusCode)); });
      req.once("error", reject); req.write(body.slice(0, 2)); finish = () => req.end(body.slice(2));
    });
    await new Promise((resolve) => setTimeout(resolve, 50));
    await request(app, "auth/logout", {}, { Authorization: `Bearer ${owner.body.token}` }); finish!();
    expect(await pending).toBe(401); expect(app.store.get("SELECT id FROM bots WHERE name='禁止晚到写入'")).toBeUndefined();
  });
  it("requires fresh validation on Core restart and preserves the mapped owner and agents", async () => {
    const f = await fixture(); const loginResult = await login(f.app, await bootstrap(f.app)); const botId = f.app.store.createBot("已有 Agent");
    await f.app.close(); f.provider.state.status = 401;
    f.app = await createPersonalApp({ dir: f.root, key: f.key, token: "new-bootstrap", memoryRuntime: false, identity: { fixtureOrigin: f.provider.origin } });
    expect((await request(f.app, "state", undefined, { Authorization: `Bearer ${loginResult.body.token}` })).status).toBe(401);
    expect(f.app.store.get("SELECT name FROM bots WHERE id=?", botId)!.name).toBe("已有 Agent");
  });
  it("prevents cross-site login, expired challenges and legacy access to an initialized Core", async () => {
    const { app } = await fixture(), headers = await bootstrap(app);
    expect((await request(app, "auth/start", { account: "owner@example.test" }, { ...headers, Origin: "https://evil.example" })).status).toBe(403);
    const txn = (await request(app, "auth/start", { account: "owner@example.test" }, headers)).body;
    app.store.run("UPDATE login_transactions SET expires_at=created_at+1 WHERE id=?", txn.transactionId);
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect((await request(app, "auth/respond", { ...txn, password: " synthetic password " }, headers)).status).toBe(401);
    expect((await login(app, headers)).status).toBe(200);
    expect((await request(app, "clients/invite", { name: "old" }, { Authorization: "Bearer synthetic-bootstrap" })).status).toBe(401);
  });
  it("attributes real tasks to the signed-in client and cancels them on logout", async () => {
    const { app } = await fixture(); const fake = await startFakeModel();
    try {
      const result = await login(app, await bootstrap(app)); const botId = app.store.createBot("抽象联系人");
      app.store.saveConfig({ provider: "openai", endpoint: fake.origin + "/v1", model: "fake", apiKey: "synthetic-key" }); fake.scripts.push({ kind: "hang" });
      const task = await request(app, "agents/input", { botId, text: "合成挂起任务", clientId: "login-task" }, { Authorization: `Bearer ${result.body.token}` });
      expect(task.status).toBe(202); expect(app.store.get("SELECT authorized_session_id FROM tasks WHERE id=?", task.body.taskId)!.authorized_session_id).toBe(result.body.sessionId);
      const deadline = Date.now() + 25_000; while (!fake.requests.length && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 30));
      expect(fake.requests, JSON.stringify(app.store.all("SELECT status,result_summary FROM tasks"))).toHaveLength(1);
      await request(app, "auth/logout", {}, { Authorization: `Bearer ${result.body.token}` });
      expect(app.store.get("SELECT status FROM tasks WHERE id=?", task.body.taskId)!.status).toMatch(/cancelling|cancelled/);
    } finally { await fake.close(); }
  }, 30_000);
});

describe("phone login", () => {
  const userServiceSecret = randomBytes(32), ownerPhone = "+8613800000000";
  async function linked() {
    const f = await fixture({ userServiceSecret, phoneLoginEnabled: true });
    f.provider.state.coreSecret = userServiceSecret;
    f.provider.state.phoneSubjects.set(ownerPhone, "synthetic-owner-uid");
    expect((await login(f.app, await bootstrap(f.app))).status).toBe(200);
    return f;
  }
  const wrongCode = (code: string | undefined) => code === "000000" ? "111111" : "000000";

  it("is offered only when Core shares a secret with the user center and phone login is explicitly enabled", async () => {
    const plain = await fixture();
    expect((await request(plain.app, "client/identity")).body).toMatchObject({ loginMethods: ["password"] });
    expect((await request(plain.app, "auth/start", { method: "sms", account: "13800000000" })).status).toBe(503);
    // Disabled by default even when Core shares a secret and upstream advertises phone login.
    const defaultOff = await fixture({ userServiceSecret });
    Object.assign(defaultOff.provider.state, { coreSecret: userServiceSecret, google: true, apple: true, appleNative: true });
    expect((await request(defaultOff.app, "client/identity")).body).toMatchObject({ loginMethods: ["password", "browser:google", "browser:apple", "apple"] });
    const refused = await request(defaultOff.app, "auth/start", { method: "sms", account: "13800000000" });
    expect(refused.status).toBe(503);
    expect(refused.body).toMatchObject({ error: "手机号登录暂未开放" });
    const phone = await fixture({ userServiceSecret, phoneLoginEnabled: true });
    phone.provider.state.coreSecret = userServiceSecret;
    expect((await request(phone.app, "client/identity")).body).toMatchObject({ loginMethods: ["password", "sms"] });
    // The offer follows the user center (cached for five minutes).
    const all = await fixture({ userServiceSecret, phoneLoginEnabled: true });
    Object.assign(all.provider.state, { coreSecret: userServiceSecret, google: true, apple: true, appleNative: true });
    expect((await request(all.app, "client/identity")).body).toMatchObject({ loginMethods: ["password", "sms", "browser:google", "browser:apple", "apple"] });
  });
  it("texts a code for the attested client, lets a mistyped code be retried, then spends the transaction", async () => {
    const { app, provider } = await linked();
    // Password logins carry the attested address too.
    expect(provider.state.attestations).toContainEqual({ route: "/v1/nexbot/login", ip: "127.0.0.1" });
    const start = await request(app, "auth/start", { method: "sms", account: "138 0000 0000", name: "手机" });
    expect(start.status).toBe(200);
    expect(start.body).toMatchObject({ challenge: "sms_otp", resendAfterSeconds: 60 });
    expect(start.body.expiresAt - Date.now()).toBeGreaterThan(9 * 60_000);
    expect(provider.state.attestations.at(-1)).toEqual({ route: "/v1/nexbot/sms/code", ip: "127.0.0.1" });
    const code = provider.state.codes.get(ownerPhone);
    expect((await request(app, "auth/respond", { ...start.body, code: "12345" })).status).toBe(400);
    expect((await request(app, "auth/respond", { ...start.body, code: wrongCode(code) })).status).toBe(401);
    const signedIn = await request(app, "auth/respond", { ...start.body, code });
    expect(signedIn.status).toBe(200);
    expect(provider.state.attestations.at(-1)).toEqual({ route: "/v1/nexbot/login/sms", ip: "127.0.0.1" });
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${signedIn.body.token}` })).status).toBe(200);
    expect(app.store.get("SELECT status,secret_ref FROM login_transactions WHERE id=?", start.body.transactionId)).toMatchObject({ status: "consumed", secret_ref: null });
    expect((await request(app, "auth/respond", { ...start.body, code })).status).toBe(401);
  });
  it("keeps the workspace untouched until the verified phone is attached with the old password", async () => {
    const { app, provider } = await linked();
    provider.state.phoneSubjects.clear();
    const start = await request(app, "auth/start", { method: "sms", account: ownerPhone });
    const verified = await request(app, "auth/respond", { ...start.body, code: provider.state.codes.get(ownerPhone) });
    expect(verified.body).toMatchObject({ status: "choose_account", provider: "phone" });
    expect(verified.body).not.toHaveProperty("ticket");
    expect(verified.cookie).toBeUndefined();
    expect(provider.state.phoneSubjects.size).toBe(0);
    const link = { ...verified.body, choice: "link", email: "owner@example.test", password: " synthetic password " };
    expect((await request(app, "auth/respond", { ...link, bindingToken: start.body.bindingToken })).status).toBe(401);
    expect((await request(app, "auth/respond", { ...link, password: "wrong" })).status).toBe(400);
    expect(provider.state.phoneSubjects.size).toBe(0);
    const signedIn = await request(app, "auth/respond", link);
    expect(signedIn.body.token).toBeTruthy();
    expect(provider.state.phoneSubjects.get(ownerPhone)).toBe("synthetic-owner-uid");
    expect((await request(app, "auth/status", undefined, { Authorization: `Bearer ${signedIn.body.token}` })).body).toMatchObject({
      authenticated: true,
      account: { needsNickname: false },
    });
    expect((await request(app, "auth/respond", { ...link, choice: "register" })).status).toBe(401);
  });
  it("requires the original authenticated session, password and OTP for a settings binding", async () => {
    const { app, provider } = await linked();
    provider.state.phoneSubjects.clear();
    const session = { Authorization: `Bearer ${(await login(app)).body.token}` };
    const other = { Authorization: `Bearer ${(await login(app)).body.token}` };
    const target = { provider: "phone", phone: ownerPhone };
    expect((await request(app, "account/link/start", { ...target, password: "wrong" }, session)).status).toBe(400);
    const start = await request(app, "account/link/start", { ...target, password: " synthetic password " }, session);
    const proof = { ...start.body, code: provider.state.codes.get(ownerPhone) };
    expect((await request(app, "account/link/confirm", proof, other)).status).toBe(410);
    expect((await request(app, "account/link/confirm", { ...proof, code: "000000" }, session)).status).toBe(400);
    expect((await request(app, "account/link/confirm", proof, session)).body).toMatchObject({ status: "linked" });
    expect((await request(app, "account/methods", {}, session)).body).toMatchObject({ phone: "**** 0000" });
    expect((await request(app, "account/link/confirm", proof, session)).status).toBe(410);
  });
  it("closes the transaction after five wrong codes without asking the user center again", async () => {
    const { app, provider } = await linked();
    const start = await request(app, "auth/start", { method: "sms", account: ownerPhone });
    const code = provider.state.codes.get(ownerPhone), before = provider.state.smsLoginCount;
    for (let attempt = 0; attempt < 5; attempt++) expect((await request(app, "auth/respond", { ...start.body, code: wrongCode(code) })).status).toBe(401);
    expect((await request(app, "auth/respond", { ...start.body, code })).status).toBe(401);
    expect(provider.state.smsLoginCount - before).toBe(5);
    expect(app.store.get("SELECT status,secret_ref FROM login_transactions WHERE id=?", start.body.transactionId)).toMatchObject({ status: "denied", secret_ref: null });
  });
  it("reports user-center refusals and keeps another account out of a single-account Core", async () => {
    const { app, provider } = await linked();
    const region = await request(app, "auth/start", { method: "sms", account: "+852 9123 4567" });
    expect(region.status).toBe(400);
    expect(region.body).toMatchObject({ error: "目前仅支持中国大陆手机号" });
    expect((await request(app, "auth/start", { method: "sms", account: "not a phone" })).status).toBe(400);
    const stranger = await request(app, "auth/start", { method: "sms", account: "13900000000" });
    const verified = await request(app, "auth/respond", { ...stranger.body, code: provider.state.codes.get("+8613900000000") });
    expect(verified.body).toMatchObject({ status: "choose_account", provider: "phone" });
    const refused = await request(app, "auth/respond", { ...verified.body, choice: "register" });
    expect(refused.status).toBe(403);
    expect([...provider.sessions.values()].filter((session) => session.subject.startsWith("synthetic-phone-")).every((session) => !session.active)).toBe(true);
    provider.state.coreSecret = undefined;
    const closed = await request(app, "auth/start", { method: "sms", account: ownerPhone });
    expect(closed.status).toBe(503);
    expect(closed.body).toMatchObject({ error: "手机号登录暂未开放" });
  });
});

describe("browser and Apple sign-in", () => {
  const userServiceSecret = randomBytes(32);
  async function linked() {
    const f = await fixture({ userServiceSecret });
    Object.assign(f.provider.state, { coreSecret: userServiceSecret, google: true, apple: true, appleNative: true });
    expect((await login(f.app, await bootstrap(f.app))).status).toBe(200);
    return f;
  }
  async function poll(app: Awaited<ReturnType<typeof createPersonalApp>>, start: { body: { transactionId: string; bindingToken: string } }) {
    return request(app, "auth/poll", { transactionId: start.body.transactionId, bindingToken: start.body.bindingToken });
  }
  /** Plays the system browser: user-center authorize page, then Core's callback. */
  async function browse(authorizeUrl: string) {
    const consent = await fetch(authorizeUrl, { redirect: "manual" });
    const callback = await fetch(consent.headers.get("location")!, { redirect: "manual" });
    return { status: callback.status, html: await callback.text(), headers: callback.headers };
  }
  it("completes Google sign-in through the browser and hands the session to the polling client once", async () => {
    const { app, provider } = await linked();
    const start = await request(app, "auth/start", { method: "browser", provider: "google", name: "浏览器" });
    expect(start.status).toBe(200);
    const body = start.body as unknown as { authorizeUrl: string; pollIntervalSeconds: number; expiresAt: number };
    const authorize = new URL(body.authorizeUrl);
    expect(authorize.origin + authorize.pathname).toBe(provider.origin + "/nexbot/authorize");
    expect(authorize.searchParams.get("redirect_uri")).toBe(app.origin + "/api/auth/callback");
    expect(authorize.searchParams.get("code_challenge_method")).toBe("S256");
    expect(authorize.searchParams.get("state")).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(body.pollIntervalSeconds).toBeGreaterThan(0);
    expect((await poll(app, start)).status).toBe(202);
    const page = await browse(body.authorizeUrl);
    expect(page.status).toBe(200);
    expect(page.html).toContain("授权完成");
    expect(page.html).not.toContain("nexbot://");
    expect(page.headers.get("referrer-policy")).toBe("no-referrer");
    expect(provider.state.attestations.at(-1)).toEqual({ route: "/v1/nexbot/token", ip: "127.0.0.1" });
    const done = await poll(app, start);
    expect(done.status).toBe(200);
    expect(done.cookie).toMatch(/^nex=/);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${done.body.token}` })).status).toBe(200);
    expect((await poll(app, start)).status).toBe(401);
    // Reloading the callback page cannot redeem anything again.
    expect((await browse(body.authorizeUrl)).html).toContain("登录未完成");
  });
  it("returns apps to the foreground, and ends cancelled or foreign sign-ins", async () => {
    const { app, provider } = await linked();
    const returning = await request(app, "auth/start", { method: "browser", provider: "apple", appReturn: true });
    expect((await browse((returning.body as unknown as { authorizeUrl: string }).authorizeUrl)).html).toContain("nexbot://auth/complete");
    provider.state.browserDeny = true;
    const cancelled = await request(app, "auth/start", { method: "browser", provider: "google" });
    expect((await browse((cancelled.body as unknown as { authorizeUrl: string }).authorizeUrl)).html).toContain("登录未完成");
    expect((await poll(app, cancelled)).status).toBe(401);
    provider.state.browserDeny = false; provider.state.browserSubject = "synthetic-other-uid";
    const foreign = await request(app, "auth/start", { method: "browser", provider: "google" });
    await browse((foreign.body as unknown as { authorizeUrl: string }).authorizeUrl);
    expect((await poll(app, foreign)).status).toBe(403);
    expect((await request(app, "auth/poll", { transactionId: foreign.body.transactionId, bindingToken: "forged" })).status).toBe(401);
    expect((await request(app, "auth/start", { method: "browser", provider: "github" })).status).toBe(400);
    provider.state.google = false;
    const closed = await fixture({ userServiceSecret });
    Object.assign(closed.provider.state, { coreSecret: userServiceSecret, nexbotSessions: true });
    expect((await login(closed.app, await bootstrap(closed.app))).status).toBe(200);
    expect((await request(closed.app, "auth/start", { method: "browser", provider: "google" })).status).toBe(503);
  });
  it("accepts a native Apple identity token only with the transaction's nonce, once", async () => {
    const { app } = await linked();
    const token = (sub: string, nonce: string) => ["header", Buffer.from(JSON.stringify({ sub, nonce: createHash("sha256").update(nonce).digest("hex") })).toString("base64url"), "signature"].join(".");
    const start = await request(app, "auth/start", { method: "apple", name: "iPhone" });
    expect(start.status).toBe(200);
    const nonce = (start.body as unknown as { nonce: string; challenge: string }).nonce;
    expect(start.body).toMatchObject({ challenge: "apple_id_token" });
    const signedIn = await request(app, "auth/respond", { ...start.body, identityToken: token("synthetic-owner-uid", nonce), authorizationCode: "code", givenName: "合成" });
    expect(signedIn.status).toBe(200);
    expect((await request(app, "auth/respond", { ...start.body, identityToken: token("synthetic-owner-uid", nonce) })).status).toBe(401);
    const other = await request(app, "auth/start", { method: "apple" });
    expect((await request(app, "auth/respond", { ...other.body, identityToken: token("synthetic-owner-uid", "another nonce") })).status).toBe(401);
    expect((await request(app, "auth/respond", { ...other.body, password: " synthetic password " })).status).toBe(401);
  });
  it("refuses to delete the owner's account on its own Core", async () => {
    const { app, provider } = await linked();
    const owner = await login(app);
    const refused = await request(app, "account/delete", { confirm: "DELETE" }, { Authorization: `Bearer ${owner.body.token}` });
    expect(refused.status).toBe(403);
    expect(provider.state.deleteCount).toBe(0);
    expect((await request(app, "account/delete", { confirm: "yes" }, { Authorization: `Bearer ${owner.body.token}` })).status).toBe(400);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${owner.body.token}` })).status).toBe(200);
  });
  it("caps active client sessions at 10 and evicts the least-recently-active session on new login", async () => {
    const { app } = await fixture({ trustProxy: true, publicOrigin: "https://bot.example.test" });
    const first = await initializePublicFixture(app, { name: "设备-1", clientInstanceId: "00000001-0000-4000-8000-000000000001" });
    const sessions: Array<{ sessionId: string; token: string }> = [{ sessionId: first.sessionId, token: first.token }];
    const baseTime = Date.now() - 100_000;
    app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", baseTime, first.sessionId);
    // The bootstrap is loopback only. Subsequent simulated clients use the public HTTPS host.
    const remoteLogin = async (i: number) => {
      const headers = { Host: "bot.example.test", "X-Forwarded-For": `198.51.100.${i}` };
      const start = await postRaw(app, "auth/start", {
        account: "owner@example.test", name: `设备-${i}`,
        clientInstanceId: `${i.toString(16).padStart(8, "0")}-0000-4000-8000-000000000001`,
      }, headers);
      expect(start.status).toBe(200);
      const res = await postRaw(app, "auth/respond", { ...start.body, password: " synthetic password " }, headers);
      expect(res.status).toBe(200);
      return res.body as { sessionId: string; token: string };
    };
    for (let i = 2; i <= 10; i++) {
      const res = await remoteLogin(i);
      app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", baseTime + i * 1_000, res.sessionId);
      sessions.push(res);
    }
    // Make 设备-2 the stalest session so eviction picks by last_seen_at, not insertion order.
    app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", baseTime - 50_000, sessions[1]!.sessionId);

    const eleventh = await remoteLogin(11);
    const listRes = await request(app, "clients", undefined, { Authorization: `Bearer ${eleventh.token}` });
    expect(listRes.status).toBe(200);
    const listBody = listRes.body as unknown as { sessions: Array<{ session_id: string }>; maxSessions: number };
    expect(listBody.maxSessions).toBe(10);
    expect(listBody.sessions).toHaveLength(10);
    expect(listBody.sessions.map((s) => s.session_id)).not.toContain(sessions[1]!.sessionId);
    expect(listBody.sessions.map((s) => s.session_id)).toContain(sessions[0]!.sessionId);
    expect(listBody.sessions.map((s) => s.session_id)).toContain(eleventh.sessionId);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${sessions[1]!.token}` })).status).toBe(401);
    expect((await request(app, "state", undefined, { Authorization: `Bearer ${sessions[0]!.token}` })).status).toBe(200);
  });
});

describe("email registration", () => {
  it("proxies email registration without forwarding upstream cookies/CSRF, auto-login, or persisting privacy", async () => {
    const { app, provider, root } = await fixture();
    expect((await login(app, await bootstrap(app))).status).toBe(200);
    const sessionsBefore = Number(app.store.get("SELECT COUNT(*) n FROM user_sessions")!.n);
    const txnsBefore = Number(app.store.get("SELECT COUNT(*) n FROM login_transactions")!.n);
    const email = "newbie@example.test";
    const displayName = "新注册用户";
    const password = " reg password 123 ";
    const strayHeaders = {
      Cookie: "nex=forged-token; user_session=forged-upstream",
      Authorization: "Bearer forged-token",
      "X-CSRF-Token": "forged-csrf",
    };

    const sent = await request(app, "auth/register/code", { email: "  Newbie@Example.Test  ", role: "admin", invite: "" }, strayHeaders);
    expect(sent.status).toBe(202);
    expect(sent.body).toEqual({ status: "accepted" });
    expect(sent.cookie).toBeUndefined();
    expect(provider.state.registerRequests.at(-1)).toEqual({
      route: "/v1/nexbot/register/code",
      body: { email },
      cookie: undefined,
      csrf: undefined,
      origin: provider.origin,
    });

    const code = provider.state.registerCodes.get(email);
    expect(code).toMatch(/^[0-9]{6}$/);

    const registered = await request(
      app,
      "auth/register",
      { email: "  Newbie@Example.Test ", displayName: `  ${displayName}  `, code, password, role: "admin", handle: "admin" },
      strayHeaders,
    );
    expect(registered.status).toBe(201);
    expect(registered.body).toEqual({ status: "registered" });
    expect(registered.cookie).toBeUndefined();
    expect(provider.state.registerRequests.at(-1)).toEqual({
      route: "/v1/nexbot/register",
      body: { email, displayName, code, password },
      cookie: undefined,
      csrf: undefined,
      origin: provider.origin,
    });

    // No auto-login, no local session or login transaction created, and no private input stored on disk.
    expect(Number(app.store.get("SELECT COUNT(*) n FROM user_sessions")!.n)).toBe(sessionsBefore);
    expect(Number(app.store.get("SELECT COUNT(*) n FROM login_transactions")!.n)).toBe(txnsBefore);
    expect((await request(app, "auth/status")).body).toMatchObject({ authenticated: false });
    for (const file of ["core.db", "core.db-wal"]) {
      try {
        const bytes = readFileSync(path.join(root, file));
        for (const secret of [email, displayName, code!, password]) {
          expect(bytes.includes(Buffer.from(secret))).toBe(false);
        }
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
      }
    }

    // Public register/code preserves upstream anti-enumeration: existing email returns 202 accepted without issuing a code.
    const existingCode = await request(app, "auth/register/code", { email: "owner@example.test" });
    expect(existingCode.status).toBe(202);
    expect(existingCode.body).toEqual({ status: "accepted" });
    expect(provider.state.registerCodes.has("owner@example.test")).toBe(false);
  });

  it("ignores client invite parameters and handles legacy invite-gated upstreams without asking for invite codes", async () => {
    const coreSecret = randomBytes(32);
    const { app, provider } = await fixture({ trustProxy: true, userServiceSecret: coreSecret });
    provider.state.coreSecret = coreSecret;
    expect((await login(app, await bootstrap(app))).status).toBe(200);
    const email = "noinvite@example.test";
    // Malformed or arbitrary invite values are ignored and never forwarded upstream.
    const sent = await request(app, "auth/register/code", { email, invite: "bad\ninvite", role: "admin" });
    expect(sent.status).toBe(202);
    expect(provider.state.registerRequests.at(-1)?.body).toEqual({ email });
    const code = provider.state.registerCodes.get(email);
    // Optional displayName defaults to the email local part, and matching passwordConfirm is accepted.
    const created = await request(app, "auth/register", {
      email,
      code,
      password: "valid-password",
      passwordConfirm: "valid-password",
      invite: "bad\ninvite",
    });
    expect(created.status).toBe(201);
    expect(created.body).toEqual({ status: "registered" });
    expect(provider.state.registerRequests.at(-1)?.body).toEqual({
      email,
      displayName: "noinvite",
      code,
      password: "valid-password",
    });

    // Legacy upstream returning invalid_invite or invite_required: register routes report registration unavailable
    // (never asking the user for an invite code), and email/continue degrades to password login.
    const legacyEmail = "invited@example.test";
    const payload = { email: legacyEmail, displayName: "新用户", code: "123456", password: "valid-password" };
    provider.state.requiredInvite = "ABCDEFGH-JKLMNOPQ-RSTUVWXY";
    for (const route of ["auth/register/code", "auth/register"]) {
      const blocked = await request(app, route, payload);
      expect(blocked.status).toBe(503);
      expect(blocked.body).toEqual({ error: "邮箱注册暂未开放", code: "identity_unavailable" });
    }
    const contInvalidInvite = await request(app, "auth/email/continue", { email: legacyEmail });
    expect(contInvalidInvite.status).toBe(200);
    expect(contInvalidInvite.body).toEqual({ status: "login", email: legacyEmail });

    provider.state.requiredInvite = undefined;
    provider.state.registerError = { status: 409, error: "invite_required" };
    for (const route of ["auth/register/code", "auth/register"]) {
      const blocked = await request(app, route, payload);
      expect(blocked.status).toBe(503);
      expect(blocked.body).toEqual({ error: "邮箱注册暂未开放", code: "identity_unavailable" });
    }
    const contInviteRequired = await request(app, "auth/email/continue", { email: legacyEmail });
    expect(contInviteRequired.status).toBe(200);
    expect(contInviteRequired.body).toEqual({ status: "login", email: legacyEmail });
  });

  it("routes email/continue between login and registration with safe degradation and policy enforcement", async () => {
    // 1. Unconfigured Core refuses email/continue.
    const unconfiguredRoot = mkdtempSync(path.join(os.tmpdir(), "nex-login-fixture-"));
    const unconfigured = await createPersonalApp({ dir: unconfiguredRoot, key: randomBytes(32), token: "synthetic-bootstrap", memoryRuntime: false, identity: false });
    try {
      expect((await request(unconfigured, "auth/email/continue", { email: "newbie@example.test" })).status).toBe(401);
    } finally {
      await unconfigured.close();
      rmSync(unconfiguredRoot, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    }

    // 2. Uninitialized Core returns { status: "login", email } without calling upstream.
    const unlinked = await fixture();
    const unlinkedRes = await request(unlinked.app, "auth/email/continue", { email: "  Owner@Example.Test  " });
    expect(unlinkedRes.status).toBe(200);
    expect(unlinkedRes.body).toEqual({ status: "login", email: "owner@example.test" });
    expect(unlinked.provider.state.registerCodeCount).toBe(0);

    // 3. Initialized Core with Core attestation: invalid email -> 400; unregistered -> register (code sent); registered -> login (no code sent).
    const coreSecret = randomBytes(32);
    const { app, provider } = await fixture({ trustProxy: true, publicOrigin: "https://bot.example.test", userServiceSecret: coreSecret });
    provider.state.coreSecret = coreSecret;
    await initializePublicFixture(app);
    const ip = (n: number) => ({ Host: "bot.example.test", "X-Forwarded-For": `10.0.40.${n}` });
    for (const bad of ["", "not-an-email", "a\nb@example.test"]) {
      const res = await postRaw(app, "auth/email/continue", { email: bad }, ip(1));
      expect(res.status).toBe(400);
      expect(res.body).toEqual({ error: "请输入有效的邮箱地址" });
    }
    expect(provider.state.emailContinueCount).toBe(0);
    expect(provider.state.registerCodeCount).toBe(0);

    const unregistered = await postRaw(app, "auth/email/continue", { email: "  FreshUser@Example.Test  " }, ip(2));
    expect(unregistered.status).toBe(200);
    expect(unregistered.body).toEqual({ status: "register", email: "freshuser@example.test", resendAfterSeconds: 60 });
    expect(provider.state.registerCodes.get("freshuser@example.test")).toMatch(/^[0-9]{6}$/);
    expect(provider.state.attestations.at(-1)).toEqual({ route: "/v1/nexbot/email/continue", ip: "10.0.40.2" });

    // Existing account routes to login via attested /v1/nexbot/email/continue even though /v1/nexbot/register/code returns 202 anti-enumeration.
    const existing = await postRaw(app, "auth/email/continue", { email: "  OWNER@Example.Test " }, ip(2));
    expect(existing.status).toBe(200);
    expect(existing.body).toEqual({ status: "login", email: "owner@example.test" });
    expect(provider.state.registerCodes.has("owner@example.test")).toBe(false);
    expect(provider.state.registerCodeCount).toBe(0);

    // 4. Graceful degradation on registration_unavailable / legacy 404 / missing Core attestation (403);
    // propagate email_unavailable (503), 429, and unexpected upstream HTTP errors (500/502/504 -> 502).
    provider.state.emailContinueError = { status: 503, error: "registration_unavailable" };
    expect((await postRaw(app, "auth/email/continue", { email: "degrade@example.test" }, ip(3))).body).toEqual({ status: "login", email: "degrade@example.test" });

    provider.state.emailContinueError = { status: 503, error: "email_unavailable" };
    const mailDown = await postRaw(app, "auth/email/continue", { email: "maildown@example.test" }, ip(3));
    expect(mailDown.status).toBe(503);
    expect(mailDown.body).toEqual({ error: "邮件暂时无法发送，请稍后重试", code: "identity_unavailable" });

    provider.state.emailContinueError = { status: 503, error: "service_busy" };
    const genericUnavailable = await postRaw(app, "auth/email/continue", { email: "busy@example.test" }, ip(3));
    expect(genericUnavailable.status).toBe(503);
    expect(genericUnavailable.body).toEqual({ error: "用户中心暂时不可用，请稍后重试", code: "identity_unavailable" });

    // Non-attestation 403 (e.g. WAF/origin rejection) and mismatched status+code must NOT degrade to login.
    for (const unexpected of [
      { status: 403, error: "origin_rejected" },
      { status: 500, error: "internal_error" },
      { status: 500, error: "registration_unavailable" },
      { status: 502, error: "bad_gateway" },
      { status: 504, error: "gateway_timeout" },
    ]) {
      provider.state.emailContinueError = unexpected;
      const failed = await postRaw(app, "auth/email/continue", { email: `upstream${unexpected.status}@example.test` }, ip(3));
      expect(failed.status).toBe(502);
      expect(failed.body).toEqual({ error: "用户中心服务异常，请稍后重试" });
    }

    provider.state.emailContinueError = { status: 429, error: "registration_unavailable" };
    expect((await postRaw(app, "auth/email/continue", { email: "limited-code@example.test" }, ip(3))).status).toBe(429);

    provider.state.emailContinueError = { status: 429, error: "rate_limited" };
    expect((await postRaw(app, "auth/email/continue", { email: "limited@example.test" }, ip(3))).status).toBe(429);

    provider.state.emailContinueError = undefined;
    provider.state.emailContinueResponse = { status: 202, body: { status: "register", resendAfterSeconds: 120 } };
    expect((await postRaw(app, "auth/email/continue", { email: "bounds-ok@example.test" }, ip(3))).body).toEqual({
      status: "register",
      email: "bounds-ok@example.test",
      resendAfterSeconds: 120,
    });
    for (const badResend of [0, -5, 601, "invalid"]) {
      provider.state.emailContinueResponse = { status: 202, body: { status: "register", resendAfterSeconds: badResend } };
      expect((await postRaw(app, "auth/email/continue", { email: "bounds-clamp@example.test" }, ip(3))).body).toEqual({
        status: "register",
        email: "bounds-clamp@example.test",
        resendAfterSeconds: 60,
      });
    }
    provider.state.emailContinueResponse = { status: 200, body: { status: "unexpected" } };
    const malformed = await postRaw(app, "auth/email/continue", { email: "bad-shape@example.test" }, ip(3));
    expect(malformed.status).toBe(502);
    expect(malformed.body).toEqual({ error: "用户中心返回了无效的邮箱验证结果" });
    provider.state.emailContinueResponse = undefined;

    provider.state.nexbotSessions = false;
    expect((await postRaw(app, "auth/email/continue", { email: "old@example.test" }, ip(3))).body).toEqual({ status: "login", email: "old@example.test" });
    provider.state.nexbotSessions = true;

    // Without Core secret / attestation -> upstream returns 403 client_attestation_required -> Core degrades safely to login.
    const unattested = await fixture({ trustProxy: true, publicOrigin: "https://bot.example.test" });
    await initializePublicFixture(unattested.app);
    const degradedNoSecret = await postRaw(unattested.app, "auth/email/continue", { email: "no-secret@example.test" }, ip(5));
    expect(degradedNoSecret.status).toBe(200);
    expect(degradedNoSecret.body).toEqual({ status: "login", email: "no-secret@example.test" });
    expect(unattested.provider.state.registerCodes.has("no-secret@example.test")).toBe(false);

    // 5. Cross-origin, cross-site, non-JSON, remote HTTP 426, and rate limiting.
    expect((await request(app, "auth/email/continue", { email: "a@example.test" }, { Origin: "https://evil.example" })).status).toBe(403);
    expect((await request(app, "auth/email/continue", { email: "a@example.test" }, { "Sec-Fetch-Site": "cross-site" })).status).toBe(403);
    const plain = await fetch(app.origin + "/api/auth/email/continue", { method: "POST", headers: { "Content-Type": "text/plain" }, body: JSON.stringify({ email: "a@example.test" }) });
    expect(plain.status).toBe(403);
    expect((await request(app, "auth/email/continue", { email: "a@example.test" }, { "X-Forwarded-For": "203.0.113.9" })).status).toBe(426);
    for (let attempt = 0; attempt < 20; attempt++) {
      expect((await postRaw(app, "auth/email/continue", { email: "owner@example.test" }, ip(4))).status).toBe(200);
    }
    expect((await postRaw(app, "auth/email/continue", { email: "owner@example.test" }, ip(4))).status).toBe(429);
  });

  it("falls back to autoLoginFailed and revokes the upstream session when single-workspace Core rejects the new account", async () => {
    const coreSecret = randomBytes(32);
    const { app, provider } = await fixture({ userServiceSecret: coreSecret });
    provider.state.coreSecret = coreSecret;
    expect((await login(app, await bootstrap(app))).status).toBe(200);
    const email = "singlews-new@example.test";
    const cont = await request(app, "auth/email/continue", { email });
    expect(cont.status).toBe(200);
    expect(cont.body).toEqual({ status: "register", email, resendAfterSeconds: 60 });
    const code = provider.state.registerCodes.get(email);
    const logoutsBefore = provider.state.logoutCount;
    const reg = await request(app, "auth/register", {
      email,
      code,
      password: "valid-password",
      passwordConfirm: "valid-password",
      autoLogin: true,
    });
    expect(reg.status).toBe(201);
    expect(reg.body).toEqual({ status: "registered", autoLoginFailed: true });
    expect(reg.cookie).toBeUndefined();
    expect(provider.state.logoutCount).toBe(logoutsBefore + 1);
    expect([...provider.sessions.entries()].filter(([token, s]) => token.startsWith("nexbot_") && s.subject.startsWith("synthetic-reg-") && s.active)).toHaveLength(0);
  });

  it("distinguishes unavailable registration, already-registered email and upstream errors", async () => {
    const { app, provider } = await fixture({ trustProxy: true, publicOrigin: "https://bot.example.test" });
    await initializePublicFixture(app);
    const payload = { email: "fresh@example.test", displayName: "用户", code: "123456", password: "valid-password" };

    provider.state.registerError = { status: 503, error: "registration_unavailable" };
    for (const route of ["auth/register/code", "auth/register"]) {
      const unavailable = await postRaw(app, route, payload, { Host: "bot.example.test", "X-Forwarded-For": "10.0.10.1" });
      expect(unavailable.status).toBe(503);
      expect(unavailable.body).toEqual({ error: "邮箱注册暂未开放", code: "identity_unavailable" });
    }

    provider.state.registerError = { status: 409, error: "conflict" };
    const conflict = await postRaw(app, "auth/register", payload, { Host: "bot.example.test", "X-Forwarded-For": "10.0.10.2" });
    expect(conflict.status).toBe(409);
    expect(conflict.body).toEqual({ error: "该邮箱已注册，请直接登录" });

    provider.state.registerError = undefined;
    const wrongCode = await postRaw(app, "auth/register", payload, { Host: "bot.example.test", "X-Forwarded-For": "10.0.10.2" });
    expect(wrongCode.status).toBe(401);
    expect(wrongCode.body).toEqual({ error: "邮箱验证码错误或已过期" });

    provider.state.registerError = { status: 503, error: "email_unavailable" };
    const mailDown = await postRaw(app, "auth/register/code", { email: payload.email }, { Host: "bot.example.test", "X-Forwarded-For": "10.0.10.2" });
    expect(mailDown.status).toBe(503);
    expect(mailDown.body).toEqual({ error: "邮件暂时无法发送，请稍后重试", code: "identity_unavailable" });

    provider.state.registerError = { status: 429, error: "rate_limited" };
    expect((await postRaw(app, "auth/register/code", { email: payload.email }, { Host: "bot.example.test", "X-Forwarded-For": "10.0.10.3" })).status).toBe(429);
    expect((await postRaw(app, "auth/register", payload, { Host: "bot.example.test", "X-Forwarded-For": "10.0.10.3" })).status).toBe(429);

    provider.state.registerError = undefined;
    provider.state.nexbotSessions = false;
    const oldUpstream = await postRaw(app, "auth/register/code", { email: payload.email }, { Host: "bot.example.test", "X-Forwarded-For": "10.0.10.3" });
    expect(oldUpstream.status).toBe(503);
    expect(oldUpstream.body).toEqual({ error: "邮箱注册暂未开放", code: "identity_unavailable" });
  });

  it("validates registration inputs locally before contacting the user center", async () => {
    const { app, provider } = await fixture({ trustProxy: true, publicOrigin: "https://bot.example.test" });
    await initializePublicFixture(app);
    const ip = (n: number) => ({ Host: "bot.example.test", "X-Forwarded-For": `10.0.20.${n}` });
    const base = { email: "valid@example.test", displayName: "合法昵称", code: "123456", password: "valid-password" };

    for (const email of ["", "not-an-email", "a\nb@example.test", `${"a".repeat(250)}@b.com`]) {
      expect((await postRaw(app, "auth/register/code", { email }, ip(1))).status).toBe(400);
      expect((await postRaw(app, "auth/register", { ...base, email }, ip(2))).status).toBe(400);
    }
    for (const displayName of ["bad\nname", "名".repeat(81), 123]) {
      expect((await postRaw(app, "auth/register", { ...base, displayName }, ip(3))).status).toBe(400);
    }
    for (const code of ["", "12345", "1234567", "12345a"]) {
      expect((await postRaw(app, "auth/register", { ...base, code }, ip(4))).status).toBe(400);
    }
    for (const password of ["short7", "密".repeat(43)]) {
      expect((await postRaw(app, "auth/register", { ...base, password }, ip(5))).status).toBe(400);
    }
    for (const passwordConfirm of ["", "different-password", null, 12345678]) {
      const mismatch = await postRaw(app, "auth/register", { ...base, passwordConfirm }, ip(6));
      expect(mismatch.status).toBe(400);
      expect(mismatch.body).toEqual({ error: "两次输入的密码不一致" });
    }
    expect(provider.state.registerCodeCount).toBe(0);
    expect(provider.state.registerCount).toBe(0);
  });

  it("enforces auth/start policy, origin, HTTPS, IP attestation, rate limits, and refuses unconfigured or uninitialized Cores", async () => {
    // 1. Unconfigured Core (identity disabled) never opens registration routes.
    const unconfiguredRoot = mkdtempSync(path.join(os.tmpdir(), "nex-login-fixture-"));
    const unconfigured = await createPersonalApp({ dir: unconfiguredRoot, key: randomBytes(32), token: "synthetic-bootstrap", memoryRuntime: false, identity: false });
    try {
      expect((await request(unconfigured, "auth/register/code", { email: "newbie@example.test" })).status).toBe(401);
      expect((await request(unconfigured, "auth/register", { email: "newbie@example.test", displayName: "新用户", code: "123456", password: "valid-password" })).status).toBe(401);
    } finally {
      await unconfigured.close();
      rmSync(unconfiguredRoot, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    }

    // 2. Uninitialized Core (owner not linked yet) refuses registration without calling upstream.
    const unlinked = await fixture();
    const boot = await bootstrap(unlinked.app);
    expect((await request(unlinked.app, "auth/register/code", { email: "newbie@example.test" })).status).toBe(409);
    expect((await request(unlinked.app, "auth/register/code", { email: "newbie@example.test" }, boot)).status).toBe(409);
    expect((await request(unlinked.app, "auth/register", { email: "newbie@example.test", displayName: "新用户", code: "123456", password: "valid-password" }, boot)).status).toBe(409);
    expect(unlinked.provider.state.registerCodeCount).toBe(0);
    expect(unlinked.provider.state.registerCount).toBe(0);

    // 3. Cross-origin, cross-site, non-JSON, remote HTTP 426, and rate limiting.
    const trusted = await fixture({ trustProxy: true, publicOrigin: "https://bot.example.test" });
    await initializePublicFixture(trusted.app);
    expect((await request(trusted.app, "auth/register/code", { email: "a@example.test" }, { Origin: "https://evil.example" })).status).toBe(403);
    expect((await request(trusted.app, "auth/register", { email: "a@example.test", displayName: "A", code: "123456", password: "valid-password" }, { "Sec-Fetch-Site": "cross-site" })).status).toBe(403);
    const plain = await fetch(trusted.app.origin + "/api/auth/register/code", { method: "POST", headers: { "Content-Type": "text/plain" }, body: JSON.stringify({ email: "a@example.test" }) });
    expect(plain.status).toBe(403);
    expect((await request(trusted.app, "auth/register/code", { email: "a@example.test" }, { "X-Forwarded-For": "203.0.113.9" })).status).toBe(426);
    expect((await request(trusted.app, "auth/register", { email: "a@example.test", displayName: "A", code: "123456", password: "valid-password" }, { "X-Forwarded-For": "203.0.113.9" })).status).toBe(426);
    expect(trusted.provider.state.registerCodeCount).toBe(0);
    expect(trusted.provider.state.registerCount).toBe(0);

    for (let attempt = 0; attempt < 20; attempt++) {
      expect((await postRaw(trusted.app, "auth/register/code", { email: "a@example.test" }, { Host: "bot.example.test", "X-Forwarded-For": "10.0.30.1" })).status).toBe(202);
    }
    expect((await postRaw(trusted.app, "auth/register/code", { email: "a@example.test" }, { Host: "bot.example.test", "X-Forwarded-For": "10.0.30.1" })).status).toBe(429);
    expect((await postRaw(trusted.app, "auth/register/code", { email: "a@example.test" }, { Host: "bot.example.test", "X-Forwarded-For": "10.0.30.2" })).status).toBe(202);

    // 4. Configured IP attestation vouches for valid forwarded client IPs and never attests loopback/empty proxy headers.
    const secret = randomBytes(32);
    const pub = await fixture({ publicOrigin: "https://bot.example.test", trustProxy: true, userServiceSecret: secret });
    pub.provider.state.coreSecret = secret;
    await initializePublicFixture(pub.app);
    pub.provider.state.attestations.length = 0;

    const loopbackHeader = await postRaw(pub.app, "auth/register/code", { email: "attested@example.test" }, { Host: "bot.example.test", "X-Forwarded-For": "127.0.0.1" });
    expect(loopbackHeader.status).toBe(202);
    expect(pub.provider.state.attestations).toEqual([]);

    const codeReq = await postRaw(pub.app, "auth/register/code", { email: "attested@example.test" }, { Host: "bot.example.test", "X-Forwarded-For": "203.0.113.42" });
    expect(codeReq.status).toBe(202);
    expect(codeReq.setCookie).toBeUndefined();
    expect(pub.provider.state.attestations.at(-1)).toEqual({ route: "/v1/nexbot/register/code", ip: "203.0.113.42" });

    const code = pub.provider.state.registerCodes.get("attested@example.test");
    const regReq = await postRaw(
      pub.app,
      "auth/register",
      { email: "attested@example.test", displayName: "验证用户", code, password: "valid-password" },
      { Host: "bot.example.test", "X-Forwarded-For": "203.0.113.42" },
    );
    expect(regReq.status).toBe(201);
    expect(regReq.body).toEqual({ status: "registered" });
    expect(regReq.setCookie).toBeUndefined();
    expect(pub.provider.state.attestations.at(-1)).toEqual({ route: "/v1/nexbot/register", ip: "203.0.113.42" });
  });
});
