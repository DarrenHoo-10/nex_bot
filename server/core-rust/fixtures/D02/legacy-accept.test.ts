// Exercise the private N command in isolation, with the production identity
// and SQLite store. Do not export an unsigned command from workspaces.ts.
import { createHmac, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import os from "node:os";
import path from "node:path";
import { runInNewContext } from "node:vm";
import { afterEach, expect, it } from "vitest";
import { ClientIdentity } from "../../../personal-os/clients.ts";
import { CoreIdentity } from "../../../personal-os/identity.ts";
import { IdentityError } from "../../../personal-os/identity-provider.ts";
import { CoreStore, hash } from "../../../personal-os/store.ts";

const source = readFileSync(new URL("../../../personal-os/workspaces.ts", import.meta.url), "utf8").replace(/\r\n?/g, "\n");
function section(from: string, to: string) {
  const start = source.indexOf(from), end = source.indexOf(to, start);
  if (start < 0 || end <= start) throw new Error("Missing legacy handler section");
  return source.slice(start, end);
}
const cleanup: Array<() => Promise<void>> = [];
afterEach(async () => { for (const close of cleanup.splice(0)) await close(); });

function fixture(validFor = 120_000) {
  const dir = mkdtempSync(path.join(os.tmpdir(), "legacy-grant-"));
  const store = new CoreStore(dir, randomBytes(32), null);
  const identity = new CoreIdentity(store, new ClientIdentity(store, "public-core"));
  cleanup.push(async () => {
    await identity.close();
    store.close();
    rmSync(dir, { recursive: true, force: true });
  });
  store.db.exec(section("CREATE TABLE IF NOT EXISTS legacy_nonces", "CREATE TABLE IF NOT EXISTS legacy_refresh"));
  const key = randomBytes(32), wid = randomUUID(), subject = "synthetic-user";
  const config = { primaryKey: hash("primary"), primaryWid: randomUUID(), cutEpoch: 1, publicOrigin: "https://example.test" };
  const app = { store, identity, changed() {}, runtime: { startRecovered() {} } };
  const apps = new Map([[wid, { app, subject, key: hash(subject) }]]);
  const invoke = runInNewContext(stripTypeScriptTypes([
    section("const uuidPattern =", "function privateFile("),
    section("function legacyEnvelope(", "function verifyLegacySession("),
    section("function legacyJson(", "/** Private listener."),
    "(request, response) => legacyCommand(signedLegacyRequest(request, config, key, apps), request, response)",
  ].join("\n")), { Buffer, URL, IdentityError, hash, randomBytes, createHmac, timingSafeEqual, config, key, apps }) as
    (request: unknown, response: unknown) => Promise<void>;

  const grantId = randomUUID(), url = "/internal/legacy/accept";
  const upstream = { subject, displayName: "Synthetic", cookie: "nexbot_" + "a".repeat(64), csrf: "fixture", expiresAt: Date.now() + validFor };
  const invokeGrant = async (data: Record<string, unknown>, tamper = false) => {
    const raw = JSON.stringify(data);
    const envelope = Buffer.from(JSON.stringify({
      version: 1, target: "N", wid, cutEpoch: config.cutEpoch, requestId: randomUUID(),
      deadline: Date.now() + 10_000, route: "POST " + url,
      nonce: randomBytes(32).toString("base64url") + "~body~" + hash(raw) + "." + hash(url),
    }));
    const request = {
      url, method: "POST",
      headers: {
        "x-nex-route": envelope.toString("base64url"),
        "x-nex-signature": createHmac("sha256", key).update(envelope).digest("base64url"),
      },
      async *[Symbol.asyncIterator]() {
        yield Buffer.from(tamper ? JSON.stringify({ ...data, options: { isNewAccount: false } }) : raw);
      },
    };
    let body = "";
    await invoke(request, {
      writeHead(status: number) { expect(status).toBe(200); },
      end(value: string) { body = value; },
    });
    return JSON.parse(body) as { token: string; sessionId: string; expiresAt: number; needsNickname?: boolean };
  };
  const send = (options?: unknown, tamper = false) =>
    invokeGrant({ grantId, upstream, name: "Client", instanceHash: null, options }, tamper);
  const cancel = (extra = {}, tamper = false) => invokeGrant({ grantId, cancel: true, ...extra }, tamper);
  return { store, identity, send, cancel, grantId };
}

it("commits the onboarding suggestion once and binds options to the signed grant and its receipt", async () => {
  const { store, send } = fixture();
  const options = { isNewAccount: true, suggestedNickname: "  Alex  " };
  await expect(send(options, true)).rejects.toMatchObject({ status: 403 });
  const login = await send(options);
  expect(login.needsNickname).toBe(true);
  expect(store.nicknameOnboardingState()).toEqual({ pending: true, suggestedNickname: "Alex" });
  expect(await send(options)).toEqual(login);
  await expect(send({ ...options, suggestedNickname: "Changed" })).rejects.toMatchObject({ status: 403 });
  expect(store.get("SELECT version FROM user_preferences WHERE key='user.nickname.onboarding'")?.version).toBe(1);
  expect(store.all("SELECT id FROM user_sessions WHERE protocol='native-v1'")).toHaveLength(1);
  expect(store.get("SELECT session_id FROM legacy_grants")?.session_id).toBe(login.sessionId);
});

it("retains the same encrypted response for the ten-minute login window, bounded by session expiry", async () => {
  for (const validFor of [120_000, 900_000]) {
    const { store, send } = fixture(validFor);
    const before = Date.now();
    const login = await send();
    const until = Number(store.get("SELECT until_ms FROM legacy_grants")?.until_ms);
    expect(until).toBeGreaterThanOrEqual(Math.min(login.expiresAt, before + 600_000));
    expect(until).toBeLessThanOrEqual(Math.min(login.expiresAt, Date.now() + 600_000));
    expect(await send()).toEqual(login);
    expect(store.get("SELECT until_ms FROM legacy_grants")?.until_ms).toBe(until);
  }
});

it("preserves ordinary grants without onboarding", async () => {
  for (const options of [undefined, {}, { isNewAccount: false, suggestedNickname: "ignored" }]) {
    const { store, send } = fixture();
    expect((await send(options)).needsNickname).toBeUndefined();
    expect(store.nicknameOnboardingState()).toEqual({ pending: false });
  }
});

it("cancels an undelivered grant even after its sealed reply expires, without a second logout", async () => {
  const { store, identity, send, cancel, grantId } = fixture();
  const login = await send({ isNewAccount: true });
  store.run("UPDATE legacy_grants SET reply=NULL,until_ms=1");
  await expect(cancel({}, true)).rejects.toMatchObject({ status: 403 });
  await expect(cancel({ name: "unexpected" })).rejects.toMatchObject({ status: 403 });
  expect(identity.locallyAllowed(login.token)).toBeTruthy();
  for (let i = 0; i < 2; i++) expect(await cancel()).toEqual({ grantId, status: "revoked" });
  expect(identity.locallyAllowed(login.token)).toBeFalsy();
  expect(store.get("SELECT version FROM user_sessions WHERE id=?", login.sessionId)?.version).toBe(2);
  await expect(send({ isNewAccount: true })).rejects.toMatchObject({ status: 403 });
});

it("fences a late accept after confirming a grant is absent", async () => {
  const { store, send, cancel, grantId } = fixture();
  for (let i = 0; i < 2; i++) expect(await cancel()).toEqual({ grantId, status: "absent" });
  await expect(send()).rejects.toMatchObject({ status: 403 });
  expect(store.all("SELECT id FROM user_sessions")).toHaveLength(0);
});

it("does not cancel a changed session and rolls back a failed receipt update", async () => {
  const { store, identity, send, cancel } = fixture();
  const login = await send();
  store.run("UPDATE user_sessions SET version=2 WHERE id=?", login.sessionId);
  await expect(cancel()).rejects.toMatchObject({ status: 403 });
  store.run("UPDATE user_sessions SET version=1 WHERE id=?", login.sessionId);
  store.db.exec("CREATE TRIGGER fail_cancel BEFORE UPDATE ON legacy_grants BEGIN SELECT RAISE(ABORT,'rollback'); END;");
  await expect(cancel()).rejects.toThrow("rollback");
  expect(identity.locallyAllowed(login.token)).toBeTruthy();
  expect(await send()).toEqual(login);
});

it("rejects invalid options before creating a workspace session, onboarding record or receipt", async () => {
  const { store, identity, send } = fixture();
  for (const options of [null, true, "yes", [], { isNewAccount: 1 }, { isNewAccount: "true" },
    { isNewAccount: null }, { suggestedNickname: false }, { suggestedNickname: null },
    { suggestedNickname: [] }, { isNewAccount: true, extra: true }, { ["__proto__"]: {} }]) {
    await expect(send(options)).rejects.toMatchObject({ status: 403 });
  }
  expect(identity.connected()).toBe(false);
  expect(store.all("SELECT id FROM user_sessions")).toHaveLength(0);
  expect(store.all("SELECT id FROM legacy_grants")).toHaveLength(0);
  expect(store.nicknameOnboardingState()).toEqual({ pending: false });
});

it("rolls back a failed receipt insert together with the login and the email onboarding prompt", async () => {
  const { store, identity, send } = fixture();
  store.db.exec("CREATE TRIGGER fail_grant BEFORE INSERT ON legacy_grants BEGIN SELECT RAISE(ABORT,'receipt failure'); END;");
  const options = { isNewAccount: true, suggestedNickname: "" };
  await expect(send(options)).rejects.toThrow("receipt failure");
  expect(identity.connected()).toBe(false);
  expect(store.all("SELECT id FROM user_sessions")).toHaveLength(0);
  expect(store.get("SELECT value_json FROM user_preferences WHERE key='user.nickname.onboarding'")).toBeUndefined();
  expect(store.all("SELECT id FROM legacy_grants")).toHaveLength(0);
  store.db.exec("DROP TRIGGER fail_grant");
  await send(options);
  expect(store.nicknameOnboardingState()).toEqual({ pending: true });
});
