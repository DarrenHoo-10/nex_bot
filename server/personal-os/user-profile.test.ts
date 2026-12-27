import { mkdtempSync, rmSync } from "node:fs";
import { randomBytes } from "node:crypto";
import path from "node:path";
import os from "node:os";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { createWorkspaceService } from "./workspaces.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
import { CoreStore, NicknameRateLimitError } from "./store.ts";
import {
  DEFAULT_NICKNAME_FALLBACK,
  NICKNAME_MAX_LENGTH,
  NICKNAME_MONTHLY_LIMIT,
  NICKNAME_WINDOW_MS,
  defaultNicknameFromIdentity,
  emailLocalPart,
  looksLikeEmail,
  parseNicknameInput,
  sanitizeSuggestedNickname,
  type UserProfile,
} from "../../shared/user-profile.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

function tempDir(prefix: string) {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  cleanups.push(() => {
    if (path.dirname(dir) === os.tmpdir() && path.basename(dir).startsWith(prefix)) {
      rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    }
  });
  return dir;
}

async function apiJson<T = Record<string, unknown>>(
  origin: string,
  route: string,
  data?: unknown,
  headers: Record<string, string> = {},
) {
  const response = await fetch(`${origin}/api/${route}`, {
    headers: { ...headers, ...(data === undefined ? {} : { "Content-Type": "application/json" }) },
    ...(data === undefined ? {} : { method: "POST", body: JSON.stringify(data) }),
  });
  const body = await response.json() as T;
  return { status: response.status, body, cookie: response.headers.get("set-cookie")?.split(";", 1)[0] };
}

async function loginPassword(
  origin: string,
  account: string,
  headers: Record<string, string> = {},
) {
  const start = await apiJson<{ transactionId: string; bindingToken: string; stepId: string }>(
    origin,
    "auth/start",
    { account, name: "测试设备" },
    headers,
  );
  expect(start.status).toBe(200);
  const res = await apiJson<{ token: string; sessionId: string }>(
    origin,
    "auth/respond",
    { ...start.body, password: " synthetic password " },
    headers,
  );
  expect(res.status).toBe(200);
  return res.body;
}

async function readSseChangeAfter(
  reader: ReadableStreamDefaultReader<Uint8Array>,
  minCursor: number,
  timeoutMs = 5_000,
): Promise<{ cursor: number }> {
  const decoder = new TextDecoder();
  let buffer = "";
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const remaining = Math.max(10, deadline - Date.now());
    const next = await Promise.race([
      reader.read(),
      new Promise<never>((_, reject) => setTimeout(() => reject(new Error("Timed out waiting for SSE change")), remaining)),
    ]);
    if (next.done) throw new Error("SSE stream closed before change event");
    buffer += decoder.decode(next.value, { stream: true });
    let sep = buffer.indexOf("\n\n");
    while (sep !== -1) {
      const frame = buffer.slice(0, sep);
      buffer = buffer.slice(sep + 2);
      const eventLine = frame.split("\n").find((line) => line.startsWith("event:"));
      const dataLine = frame.split("\n").find((line) => line.startsWith("data:"));
      if (eventLine?.includes("change") && dataLine) {
        const parsed = JSON.parse(dataLine.slice("data:".length).trim()) as { cursor?: number };
        if (typeof parsed.cursor === "number" && parsed.cursor > minCursor) {
          return { cursor: parsed.cursor };
        }
      }
      sep = buffer.indexOf("\n\n");
    }
  }
  throw new Error("Timed out waiting for SSE change");
}

describe("user-profile shared helpers", () => {
  it("strictly validates emails and preserves non-email display names containing @", () => {
    expect(looksLikeEmail("alice.wang@example.com")).toBe(true);
    expect(looksLikeEmail("  bob+tag@sub.nexorai.cn  ")).toBe(true);
    expect(looksLikeEmail("owner@example.test")).toBe(true);

    for (const nonEmail of [
      "研发 @ 2026",
      "研发@2026",
      "team@",
      "@example.com",
      "@alice",
      "a@b@c.com",
      "user@.example.com",
      "user@example..com",
      "user@example.com.",
      "user@domain.c",
      "no-at-sign",
      "",
    ]) {
      expect(looksLikeEmail(nonEmail), `looksLikeEmail(${JSON.stringify(nonEmail)})`).toBe(false);
      expect(emailLocalPart(nonEmail), `emailLocalPart(${JSON.stringify(nonEmail)})`).toBe("");
    }

    expect(emailLocalPart("alice.wang@example.com")).toBe("alice.wang");
    expect(emailLocalPart("  bob+tag@nexorai.cn  ")).toBe("bob+tag");

    expect(defaultNicknameFromIdentity({ displayName: "alice@example.com" })).toBe("alice");
    expect(defaultNicknameFromIdentity({ displayName: "研发 @ 2026" })).toBe("研发 @ 2026");
    expect(defaultNicknameFromIdentity({ displayName: "team@" })).toBe("team@");
    expect(defaultNicknameFromIdentity({ displayName: "研发@2026" })).toBe("研发@2026");
    expect(defaultNicknameFromIdentity({ displayName: "@alice" })).toBe("@alice");
    expect(defaultNicknameFromIdentity({ displayName: "Owner", email: "owner@example.test" })).toBe("owner");
    expect(defaultNicknameFromIdentity({ displayName: "Owner", email: "team@" })).toBe(DEFAULT_NICKNAME_FALLBACK);
    expect(defaultNicknameFromIdentity({ displayName: "Owner" })).toBe(DEFAULT_NICKNAME_FALLBACK);
    expect(defaultNicknameFromIdentity({ displayName: "   " })).toBe(DEFAULT_NICKNAME_FALLBACK);
    expect(defaultNicknameFromIdentity({ displayName: "演示用户", email: "demo@example.test" })).toBe("演示用户");

    const longEmail = `${"a".repeat(50)}@example.com`;
    expect(Array.from(defaultNicknameFromIdentity({ displayName: longEmail })).length).toBe(NICKNAME_MAX_LENGTH);
  });

  it("validates custom nickname input", () => {
    expect(parseNicknameInput("  小明  ")).toBe("小明");
    expect(parseNicknameInput("研发 @ 2026")).toBe("研发 @ 2026");
    expect(() => parseNicknameInput("")).toThrow("昵称不能为空");
    expect(() => parseNicknameInput("   ")).toThrow("昵称不能为空");
    expect(() => parseNicknameInput("bad\nname")).toThrow("控制字符");
    expect(() => parseNicknameInput("x".repeat(NICKNAME_MAX_LENGTH + 1))).toThrow(`不能超过 ${NICKNAME_MAX_LENGTH}`);
  });
  it("sanitizes onboarding suggested nicknames by filtering emails/placeholders and clamping length", () => {
    expect(sanitizeSuggestedNickname("  Alex  ")).toBe("Alex");
    expect(sanitizeSuggestedNickname("Alex\nWang")).toBe("Alex Wang");
    expect(sanitizeSuggestedNickname("alice@example.com")).toBe("");
    expect(sanitizeSuggestedNickname("owner")).toBe("");
    expect(sanitizeSuggestedNickname("Owner")).toBe("");
    expect(sanitizeSuggestedNickname(DEFAULT_NICKNAME_FALLBACK)).toBe("");
    expect(sanitizeSuggestedNickname("")).toBe("");
    expect(sanitizeSuggestedNickname("   ")).toBe("");
    expect(Array.from(sanitizeSuggestedNickname("名".repeat(45))).length).toBe(NICKNAME_MAX_LENGTH);
  });
});

describe("migration 117 and store rate limit", () => {
  it("replays migration 117 cleanly on a true pre-114 users table lacking nickname and email columns", () => {
    const dir = tempDir("nex-nickname-mig-");
    const key = randomBytes(32);
    const bootstrap = new CoreStore(dir, key, "tok-1");
    bootstrap.close();

    // Downgrade core.db to an authentic pre-114 schema: users has ONLY (id, display_name, status, created_at, version).
    const rawDb = new DatabaseSync(path.join(dir, "core.db"));
    rawDb.exec("PRAGMA foreign_keys=OFF;");
    rawDb.exec("BEGIN IMMEDIATE;");
    rawDb.exec(`
      DROP TRIGGER IF EXISTS sync_users_UPDATE;
      DROP TABLE IF EXISTS user_nickname_changes;
      CREATE TABLE users_pre114 (
        id TEXT PRIMARY KEY,
        display_name TEXT NOT NULL,
        status TEXT NOT NULL CHECK (status IN ('active','disabled','deleted')),
        created_at INTEGER NOT NULL,
        version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0)
      ) STRICT;
      INSERT INTO users_pre114(id, display_name, status, created_at, version)
      SELECT id, 'legacy.user@nexorai.com', status, created_at, version FROM users;
      INSERT INTO users_pre114(id, display_name, status, created_at, version)
      VALUES
        ('user-at-space', '研发 @ 2026', 'active', 1760000000000, 1),
        ('user-trailing-at', 'team@', 'active', 1760000000000, 1),
        ('user-empty', '   ', 'active', 1760000000000, 1);
      DROP TABLE users;
      ALTER TABLE users_pre114 RENAME TO users;
      DELETE FROM schema_migrations WHERE version=117;
    `);
    rawDb.exec("COMMIT;");
    rawDb.exec("PRAGMA foreign_keys=ON;");

    const preCols = (rawDb.prepare("PRAGMA table_info(users)").all() as Array<{ name: string }>).map((c) => c.name);
    expect(preCols).toEqual(["id", "display_name", "status", "created_at", "version"]);
    expect(rawDb.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='user_nickname_changes'").get()).toBeUndefined();
    expect(rawDb.prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND name='sync_users_UPDATE'").get()).toBeUndefined();
    rawDb.close();

    // Open CoreStore: migration 117 must add columns/table/trigger and backfill strictly valid emails only.
    const migrated = new CoreStore(dir, key, "tok-1");
    const postCols = migrated.all("PRAGMA table_info(users)").map((c) => String(c.name));
    expect(postCols).toEqual(expect.arrayContaining(["id", "display_name", "status", "created_at", "version", "nickname", "email"]));
    expect(migrated.get("SELECT version FROM schema_migrations WHERE version=117")).toBeTruthy();
    expect(migrated.get("SELECT name FROM sqlite_master WHERE type='table' AND name='user_nickname_changes'")).toBeTruthy();
    expect(migrated.get("SELECT name FROM sqlite_master WHERE type='trigger' AND name='sync_users_UPDATE'")).toBeTruthy();
    expect(migrated.get("PRAGMA foreign_key_check")).toBeUndefined();

    expect(migrated.get("SELECT display_name, nickname, email FROM users WHERE id=?", migrated.owner)).toEqual({
      display_name: "legacy.user",
      nickname: null,
      email: "legacy.user@nexorai.com",
    });
    expect(migrated.get("SELECT display_name, nickname, email FROM users WHERE id='user-at-space'")).toEqual({
      display_name: "研发 @ 2026",
      nickname: null,
      email: null,
    });
    expect(migrated.get("SELECT display_name, nickname, email FROM users WHERE id='user-trailing-at'")).toEqual({
      display_name: "team@",
      nickname: null,
      email: null,
    });
    expect(migrated.get("SELECT display_name, nickname, email FROM users WHERE id='user-empty'")).toEqual({
      display_name: DEFAULT_NICKNAME_FALLBACK,
      nickname: null,
      email: null,
    });
    expect(migrated.userProfile()).toEqual({
      nickname: "legacy.user",
      isCustom: false,
      version: expect.any(Number),
      quota: { used: 0, limit: NICKNAME_MONTHLY_LIMIT, remaining: NICKNAME_MONTHLY_LIMIT, resetAt: null, window: "month" },
      needsNickname: false,
    });
    migrated.close();

    // Replaying on a partially-upgraded DB (columns already exist, migration 117 row absent) is also idempotent.
    const partialDb = new DatabaseSync(path.join(dir, "core.db"));
    partialDb.exec("DELETE FROM schema_migrations WHERE version=117;");
    partialDb.close();

    const replayed = new CoreStore(dir, key, "tok-1");
    cleanups.push(() => replayed.close());
    expect(replayed.get("SELECT version FROM schema_migrations WHERE version=117")).toBeTruthy();
    expect(replayed.userProfile().nickname).toBe("legacy.user");
    expect(replayed.userProfile("user-at-space").nickname).toBe("研发 @ 2026");
    expect(replayed.userProfile("user-trailing-at").nickname).toBe("team@");
  });

  it("enforces 3 changes per 30-day window and frees slots once 30 days elapse", () => {
    const dir = tempDir("nex-nickname-limit-");
    const store = new CoreStore(dir, randomBytes(32), "tok-1");
    cleanups.push(() => store.close());

    const t0 = 1_760_000_000_000;
    expect(store.userProfile(store.owner, t0).nickname).toBe(DEFAULT_NICKNAME_FALLBACK);

    const p1 = store.updateUserNickname({ nickname: "昵称一" }, store.owner, t0);
    expect(p1).toMatchObject({ nickname: "昵称一", isCustom: true, quota: { used: 1, limit: 3, remaining: 2, resetAt: null } });

    // Saving the exact same nickname is a no-op and does not consume quota.
    const same = store.updateUserNickname({ nickname: "昵称一" }, store.owner, t0 + 1000);
    expect(same.quota.used).toBe(1);
    expect(same.quota.remaining).toBe(2);

    const p2 = store.updateUserNickname({ nickname: "昵称二" }, store.owner, t0 + 10_000);
    expect(p2.quota).toMatchObject({ used: 2, remaining: 1, resetAt: null });

    const p3 = store.updateUserNickname({ nickname: "昵称三" }, store.owner, t0 + 20_000);
    expect(p3.quota).toMatchObject({ used: 3, remaining: 0, resetAt: t0 + NICKNAME_WINDOW_MS });

    let caught: unknown;
    try {
      store.updateUserNickname({ nickname: "昵称四" }, store.owner, t0 + 30_000);
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(NicknameRateLimitError);
    expect((caught as NicknameRateLimitError).status).toBe(429);
    expect((caught as NicknameRateLimitError).code).toBe("nickname_rate_limited");
    expect((caught as NicknameRateLimitError).quota).toMatchObject({ used: 3, limit: 3, remaining: 0 });

    // Right after the oldest change expires (t0 + 30 days + 1ms), one slot is available again.
    const p4 = store.updateUserNickname({ nickname: "昵称四" }, store.owner, t0 + NICKNAME_WINDOW_MS + 1);
    expect(p4).toMatchObject({ nickname: "昵称四", isCustom: true, quota: { used: 3, remaining: 0, resetAt: t0 + 10_000 + NICKNAME_WINDOW_MS } });
  });

  it("handles nickname onboarding via user_preferences without consuming monthly quota", () => {
    const dir = tempDir("nex-nickname-onboard-");
    const store = new CoreStore(dir, randomBytes(32), "tok-1");
    cleanups.push(() => store.close());

    const t0 = 1_760_000_000_000;
    expect(store.nicknameOnboardingState()).toEqual({ pending: false });
    expect(store.userProfile(store.owner, t0).needsNickname).toBe(false);

    // Email/placeholder suggestions are stripped, while valid names are preserved and clamped.
    store.markNicknameOnboardingPending("alice@example.com");
    expect(store.nicknameOnboardingState()).toEqual({ pending: true });
    expect(store.userProfile(store.owner, t0)).toMatchObject({ needsNickname: true });
    expect(store.userProfile(store.owner, t0)).not.toHaveProperty("suggestedNickname");

    store.syncUpstreamUserIdentity({ displayName: "Alex", email: "alex@example.com" });
    store.markNicknameOnboardingPending("Alex");
    expect(store.nicknameOnboardingState()).toEqual({ pending: true, suggestedNickname: "Alex" });
    expect(store.userProfile(store.owner, t0)).toMatchObject({
      nickname: "Alex",
      isCustom: false,
      needsNickname: true,
      suggestedNickname: "Alex",
    });

    // Confirming the exact same name as current.nickname persists users.nickname, clears onboarding, and uses 0 quota.
    const confirmed = store.updateUserNickname({ nickname: "Alex" }, store.owner, t0);
    expect(confirmed).toMatchObject({
      nickname: "Alex",
      isCustom: true,
      needsNickname: false,
      quota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
    });
    expect(confirmed).not.toHaveProperty("suggestedNickname");
    expect(store.nicknameOnboardingState()).toEqual({ pending: false });
    expect(Number(store.get("SELECT COUNT(*) n FROM user_nickname_changes WHERE user_id=?", store.owner)?.n)).toBe(0);

    // Calling markNicknameOnboardingPending again after custom nickname is set is a no-op.
    store.markNicknameOnboardingPending("ShouldNotOverride");
    expect(store.nicknameOnboardingState()).toEqual({ pending: false });

    // Subsequent normal nickname updates still have the full 3/month quota.
    const next = store.updateUserNickname({ nickname: "Alex2" }, store.owner, t0 + 1000);
    expect(next).toMatchObject({ nickname: "Alex2", isCustom: true, needsNickname: false, quota: { used: 1, remaining: 2 } });
  });
});

describe("nickname HTTP API, login integration, concurrency, SSE sync, and multi-workspace isolation", () => {
  it("derives default from email on login, preserves custom nickname across re-login, and enforces HTTP 429", async () => {
    const dir = tempDir("nex-nickname-http-");
    const provider = await startFakeIdentity({ displayName: "owner@example.test" });
    provider.state.nexbotSessions = true;
    cleanups.push(() => provider.close());

    const key = randomBytes(32);
    let app = await createPersonalApp({
      dir,
      key,
      token: "synthetic-bootstrap",
      memoryRuntime: false,
      identity: { fixtureOrigin: provider.origin },
    });
    cleanups.push(async () => { await app.close(); });

    const boot = await apiJson(app.origin, "session", { token: "synthetic-bootstrap" });
    const session = await loginPassword(app.origin, "owner@example.test", { Cookie: boot.cookie! });
    const auth = { Authorization: `Bearer ${session.token}` };

    // Default derived from email local part before `@`.
    const status0 = await apiJson<{ account: { displayName: string; nickname: string; nicknameIsCustom: boolean; nicknameQuota: UserProfile["quota"] } }>(
      app.origin,
      "auth/status",
      undefined,
      auth,
    );
    expect(status0.status).toBe(200);
    expect(status0.body.account).toMatchObject({
      displayName: "owner",
      nickname: "owner",
      nicknameIsCustom: false,
      nicknameQuota: { used: 0, limit: 3, remaining: 3, resetAt: null, window: "month" },
    });

    const state0 = await apiJson<{ userProfile: UserProfile }>(app.origin, "state", undefined, auth);
    expect(state0.status).toBe(200);
    expect(state0.body.userProfile).toMatchObject({ nickname: "owner", isCustom: false, quota: { remaining: 3 } });

    // Unauthenticated rejected with 401.
    expect((await apiJson(app.origin, "user/nickname", { nickname: "未授权" })).status).toBe(401);
    expect((await apiJson(app.origin, "user/profile")).status).toBe(401);

    // Invalid input rejected with 400.
    expect((await apiJson(app.origin, "user/nickname", { nickname: "   " }, auth)).status).toBe(400);
    expect((await apiJson(app.origin, "user/nickname", { nickname: "a".repeat(33) }, auth)).status).toBe(400);

    // Three valid changes succeed.
    const u1 = await apiJson<UserProfile>(app.origin, "user/nickname", { nickname: "小李" }, auth);
    expect(u1.status).toBe(200);
    expect(u1.body).toMatchObject({ nickname: "小李", isCustom: true, quota: { used: 1, remaining: 2 } });

    // Reflected immediately in /api/auth/status, /api/state, /api/user/profile.
    expect((await apiJson<{ account: { displayName: string } }>(app.origin, "auth/status", undefined, auth)).body.account.displayName).toBe("小李");
    expect((await apiJson<{ userProfile: UserProfile }>(app.origin, "state", undefined, auth)).body.userProfile.nickname).toBe("小李");
    expect((await apiJson<UserProfile>(app.origin, "user/profile", undefined, auth)).body.nickname).toBe("小李");

    // Re-login on a second device does NOT overwrite the custom nickname.
    const second = await loginPassword(app.origin, "owner@example.test");
    const auth2 = { Authorization: `Bearer ${second.token}` };
    expect((await apiJson<{ account: { displayName: string } }>(app.origin, "auth/status", undefined, auth2)).body.account.displayName).toBe("小李");

    // 2nd and 3rd changes succeed; 4th returns HTTP 429 with code and quota.
    expect((await apiJson<UserProfile>(app.origin, "user/nickname", { nickname: "大李" }, auth2)).body.quota.remaining).toBe(1);
    const [c3, c4] = await Promise.all([
      apiJson<UserProfile & { code?: string; error?: string }>(app.origin, "user/nickname", { nickname: "老李" }, auth),
      apiJson<UserProfile & { code?: string; error?: string }>(app.origin, "user/nickname", { nickname: "新李" }, auth2),
    ]);
    const statuses = [c3.status, c4.status].sort((a, b) => a - b);
    expect(statuses).toEqual([200, 429]);
    const limited = c3.status === 429 ? c3 : c4;
    expect(limited.body.code).toBe("nickname_rate_limited");
    expect(limited.body.error).toContain("每月最多修改 3 次");
    expect(limited.body.quota).toMatchObject({ used: 3, limit: 3, remaining: 0 });

    // Persists across Core restart.
    await app.close();
    app = await createPersonalApp({
      dir,
      key,
      token: "synthetic-bootstrap",
      memoryRuntime: false,
      identity: { fixtureOrigin: provider.origin },
    });
    const afterRestart = await apiJson<UserProfile>(app.origin, "user/profile", undefined, auth2);
    expect(afterRestart.status).toBe(200);
    expect(afterRestart.body).toMatchObject({ isCustom: true, quota: { used: 3, remaining: 0 } });
  });

  it("preserves non-email upstream display names with @ (such as '研发 @ 2026') on login", async () => {
    const dir = tempDir("nex-nickname-nonemail-");
    const provider = await startFakeIdentity({ displayName: "研发 @ 2026" });
    provider.state.nexbotSessions = true;
    cleanups.push(() => provider.close());

    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: "synthetic-bootstrap",
      memoryRuntime: false,
      identity: { fixtureOrigin: provider.origin },
    });
    cleanups.push(async () => { await app.close(); });

    const boot = await apiJson(app.origin, "session", { token: "synthetic-bootstrap" });
    const session = await loginPassword(app.origin, "owner@example.test", { Cookie: boot.cookie! });
    const auth = { Authorization: `Bearer ${session.token}` };

    const profile = await apiJson<UserProfile>(app.origin, "user/profile", undefined, auth);
    expect(profile.status).toBe(200);
    expect(profile.body).toMatchObject({ nickname: "研发 @ 2026", isCustom: false });
    expect(app.store.get("SELECT email FROM users WHERE id=?", app.store.owner)?.email).toBe("owner@example.test");
  });

  it("strictly caps quota at 3 under a burst of 6 concurrent nickname updates", async () => {
    const dir = tempDir("nex-nickname-concurrent-");
    const provider = await startFakeIdentity({ displayName: "owner@example.test" });
    provider.state.nexbotSessions = true;
    cleanups.push(() => provider.close());

    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: "synthetic-bootstrap",
      memoryRuntime: false,
      identity: { fixtureOrigin: provider.origin },
    });
    cleanups.push(async () => { await app.close(); });

    const boot = await apiJson(app.origin, "session", { token: "synthetic-bootstrap" });
    const s1 = await loginPassword(app.origin, "owner@example.test", { Cookie: boot.cookie! });
    const s2 = await loginPassword(app.origin, "owner@example.test");

    const results = await Promise.all(
      ["并发一", "并发二", "并发三", "并发四", "并发五", "并发六"].map((nickname, idx) =>
        apiJson<UserProfile & { code?: string; error?: string }>(
          app.origin,
          "user/nickname",
          { nickname },
          { Authorization: `Bearer ${idx % 2 === 0 ? s1.token : s2.token}` },
        ),
      ),
    );

    const ok = results.filter((r) => r.status === 200);
    const limited = results.filter((r) => r.status === 429);
    expect(ok).toHaveLength(NICKNAME_MONTHLY_LIMIT);
    expect(limited).toHaveLength(6 - NICKNAME_MONTHLY_LIMIT);
    for (const denied of limited) {
      expect(denied.body.code).toBe("nickname_rate_limited");
      expect(denied.body.quota).toMatchObject({ used: 3, limit: 3, remaining: 0 });
    }
    expect(Number(app.store.get("SELECT COUNT(*) n FROM user_nickname_changes WHERE user_id=?", app.store.owner)?.n)).toBe(3);

    const finalProfile = await apiJson<UserProfile>(app.origin, "user/profile", undefined, { Authorization: `Bearer ${s1.token}` });
    expect(finalProfile.body.quota).toMatchObject({ used: 3, limit: 3, remaining: 0 });
    expect(ok.map((r) => r.body.nickname)).toContain(finalProfile.body.nickname);
  });

  it("emits SSE change event and syncs /api/state userProfile to another session immediately", async () => {
    const dir = tempDir("nex-nickname-sse-");
    const provider = await startFakeIdentity({ displayName: "owner@example.test" });
    provider.state.nexbotSessions = true;
    cleanups.push(() => provider.close());

    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: "synthetic-bootstrap",
      memoryRuntime: false,
      identity: { fixtureOrigin: provider.origin },
    });
    cleanups.push(async () => { await app.close(); });

    const boot = await apiJson(app.origin, "session", { token: "synthetic-bootstrap" });
    const deviceA = await loginPassword(app.origin, "owner@example.test", { Cookie: boot.cookie! });
    const deviceB = await loginPassword(app.origin, "owner@example.test");
    const authA = { Authorization: `Bearer ${deviceA.token}` };
    const authB = { Authorization: `Bearer ${deviceB.token}` };

    const beforeState = await apiJson<{ sync: { cursor: number }; userProfile: UserProfile }>(app.origin, "state", undefined, authB);
    expect(beforeState.status).toBe(200);
    expect(beforeState.body.userProfile.nickname).toBe("owner");
    const initialCursor = beforeState.body.sync.cursor;

    const controller = new AbortController();
    cleanups.push(() => controller.abort());
    const sse = await fetch(`${app.origin}/api/events`, {
      headers: { ...authB, Accept: "text/event-stream" },
      signal: controller.signal,
    });
    expect(sse.status).toBe(200);
    const reader = sse.body!.getReader();
    cleanups.push(() => reader.cancel().catch(() => {}));

    const waitChange = readSseChangeAfter(reader, initialCursor);
    const update = await apiJson<UserProfile>(app.origin, "user/nickname", { nickname: "跨端同步昵称" }, authA);
    expect(update.status).toBe(200);

    const change = await waitChange;
    expect(change.cursor).toBeGreaterThan(initialCursor);

    const afterState = await apiJson<{ sync: { cursor: number }; userProfile: UserProfile }>(app.origin, "state", undefined, authB);
    expect(afterState.status).toBe(200);
    expect(afterState.body.userProfile).toMatchObject({
      nickname: "跨端同步昵称",
      isCustom: true,
      quota: { used: 1, limit: 3, remaining: 2 },
    });
    const afterProfile = await apiJson<UserProfile>(app.origin, "user/profile", undefined, authB);
    expect(afterProfile.body).toEqual(afterState.body.userProfile);
  });

  it("isolates nickname and monthly quota per account workspace", async () => {
    const dir = tempDir("nex-nickname-ws-");
    const provider = await startFakeIdentity({ displayName: "Owner" });
    provider.state.nexbotSessions = true;
    cleanups.push(() => provider.close());

    const app = await createWorkspaceService({
      dir,
      key: randomBytes(32),
      token: "synthetic-bootstrap",
      memoryRuntime: false,
      identity: { fixtureOrigin: provider.origin },
    });
    cleanups.push(async () => { await app.close(); });

    const boot = await apiJson(app.origin, "session", { token: "synthetic-bootstrap" });
    const owner = await loginPassword(app.origin, "owner@example.test", { Cookie: boot.cookie! });
    const other = await loginPassword(app.origin, "other@example.test");

    // Both workspaces derived defaults from their own login emails because upstream displayName was "Owner".
    expect((await apiJson<UserProfile>(app.origin, "user/profile", undefined, { Authorization: `Bearer ${owner.token}` })).body.nickname).toBe("owner");
    expect((await apiJson<UserProfile>(app.origin, "user/profile", undefined, { Authorization: `Bearer ${other.token}` })).body.nickname).toBe("other");

    // Exhaust owner's 3 monthly changes.
    for (const name of ["一", "二", "三"]) {
      expect((await apiJson(app.origin, "user/nickname", { nickname: name }, { Authorization: `Bearer ${owner.token}` })).status).toBe(200);
    }
    expect((await apiJson(app.origin, "user/nickname", { nickname: "四" }, { Authorization: `Bearer ${owner.token}` })).status).toBe(429);

    // Other user still has all 3 changes and unaffected nickname.
    const otherRes = await apiJson<UserProfile>(app.origin, "user/nickname", { nickname: "他人昵称" }, { Authorization: `Bearer ${other.token}` });
    expect(otherRes.status).toBe(200);
    expect(otherRes.body).toMatchObject({ nickname: "他人昵称", quota: { used: 1, remaining: 2 } });
  });
});
