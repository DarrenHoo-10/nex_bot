import { randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { expect, it } from "vitest";
import { CoreStore } from "./store.ts";
import { createPersonalApp } from "./index.ts";
import { createWorkspaceService } from "./workspaces.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
import { CUSTOM_AVATAR_MAX_BYTES, defaultAppearance, parseAppearance, parseUserAppearance, plushIds, storedUserAppearance, userPortraits, type Appearance } from "../../shared/personal-appearance.ts";
import { plushArt, plushEyes } from "../../shared/plush-art.ts";
import { imageDimensions } from "../../shared/provider-icon.ts";
import { backfillUserAvatars } from "../../scripts/backfill-user-avatars.ts";

it("adds selectable companions without remapping the original six default slots", () => {
  const original = ["blue", "green", "apricot", "iris", "petal", "slate"];
  expect(plushIds).toEqual([...original, "gold", "lagoon", "berry"]);
  expect(defaultAppearance("a", "a").id).toBe("blue");
  // UTF-16 codes 96 through 101 cover the six original slots and differ modulo nine.
  expect(original.map((_, index) => defaultAppearance(String.fromCharCode(96 + index)).id)).toEqual(original);
  for (const id of plushIds) {
    const body = readFileSync(new URL(`../../public/companions/plush/${id}.webp`, import.meta.url));
    expect(imageDimensions(body, "image/webp")).toEqual({ width: 448, height: id === "green" ? 424 : 448 });
    expect(plushEyes(id)).toBe(id === "green" ? "green-eyes" : "blue-eyes");
    expect(plushArt[id].name).toBeTruthy();
    if (!original.includes(id)) expect(() => storedUserAppearance({ kind: "plush", id })).toThrow();
  }
});

it("keeps account portraits separate from assistants and ships each selectable preset", () => {
  expect(userPortraits.map(p => p.id)).toEqual(["shades", "cap", "hoops", "beanie", "breeze", "beat"]);
  expect(new Set(userPortraits.map(item => item.name)).size).toBe(6);
  for (const { id } of userPortraits) {
    const sheet = readFileSync(new URL(`../../public/companions/plush/motion-${id}.webp`, import.meta.url));
    expect(imageDimensions(sheet, "image/webp")).toEqual({ width: 8 * 192, height: 6 * 192 });
    const appearance = { kind: "preset", id };
    expect(parseUserAppearance(appearance)).toEqual(appearance);
    expect(() => parseAppearance(appearance)).toThrow();
    const bytes = readFileSync(new URL(`../../public/companions/plush/user-${id}.webp`, import.meta.url));
    expect(imageDimensions(bytes, "image/webp")).toEqual({ width: 384, height: 384 });
  }
  for (const retired of [{ kind: "plush", id: "petal" }, { kind: "preset", id: "bunny" }, { kind: "preset", id: "heart" }]) {
    expect(() => parseUserAppearance(retired)).toThrow();
    expect(storedUserAppearance(retired)).toEqual({ kind: "preset", id: "breeze" });
  }
  expect(() => parseUserAppearance({ kind: "preset", id: "../other" })).toThrow();
});

it("only backfills missing avatars at release and preserves choices across dry runs and retries", () => {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-user-portrait-"));
  const key = randomBytes(32);
  const other = path.join(root, "account-workspaces", "a".repeat(64));
  const third = path.join(root, "account-workspaces", "b".repeat(64));
  function withStore<T>(dir: string, read: (store: CoreStore) => T) {
    const store = new CoreStore(dir, key, "synthetic-bootstrap");
    try { return read(store); } finally { store.close(); }
  }
  const record = (dir: string) => withStore(dir, store => store.get("SELECT * FROM user_preferences WHERE key='user.avatar'"));
  try {
    const initial = withStore(root, store => store.userAvatar());
    expect(withStore(root, store => store.userAvatar())).toEqual(initial);
    expect(record(root)).toBeUndefined();
    expect(record(other)).toBeUndefined();
    withStore(third, store => store.updateUserAvatar({ appearance: { kind: "preset", id: "shades" }, version: 0 }));
    const chosen = record(third);
    expect(backfillUserAvatars(root)).toEqual({ dryRun: true, workspaces: 3, missingBefore: 2, assigned: 0 });
    expect(record(root)).toBeUndefined();
    expect(record(other)).toBeUndefined();
    expect(backfillUserAvatars(root, true)).toEqual({ dryRun: false, workspaces: 3, missingBefore: 2, assigned: 2 });
    const assigned = [record(root), record(other)];
    for (const dir of [root, other]) {
      const avatar = withStore(dir, store => store.userAvatar());
      expect(avatar).toMatchObject({ appearance: { kind: "preset" }, animated: true, version: 0 });
      expect(userPortraits.map(item => item.id)).toContain(avatar.appearance.id);
    }
    expect(backfillUserAvatars(root, true)).toMatchObject({ missingBefore: 0, assigned: 0 });
    expect([record(root), record(other)]).toEqual(assigned);
    expect(record(third)).toEqual(chosen);
  } finally {
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
});

it("migrates built-ins once without touching existing plush selections, custom metadata or uploaded bytes", () => {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-plush-upgrade-"));
  const key = randomBytes(32);
  const open = () => new CoreStore(root, key, "synthetic-bootstrap");
  let store = open();
  try {
    const first = store.createBot("Default");
    const existing = store.createBot("Plush", undefined, { kind: "plush", id: "petal" });
    const bytes = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10, 1, 2, 3]);
    const upload = store.saveCustomAvatar({ data: bytes.toString("base64") });
    const custom = store.createBot("Custom", undefined, { kind: "custom", id: upload.id });
    const look = (id: string) => store.get("SELECT * FROM bot_appearance WHERE bot_id=?", id);
    const originalCustom = look(custom), originalPlush = look(existing);
    const legacy = [
      [{ kind: "portrait", id: "rabbit" }, "petal"],
      [{ kind: "companion", shape: "soft", color: "ink" }, "slate"],
      [{ kind: "graphic", id: "secretary-01" }, "blue"],
      [{ kind: "q", id: "purple-cat" }, "iris"],
    ] as const;
    const migrated = legacy.map(([old, id]) => {
      const bot = store.createBot(old.kind);
      store.insert("bot_appearance", { bot_id: bot, appearance_json: JSON.stringify(old), version: 7 });
      expect(() => parseAppearance(old)).toThrow();
      return { bot, id };
    });
    store.run("DELETE FROM schema_migrations WHERE version=92");
    for (let restart = 0; restart < 2; restart++) {
      store.close();
      store = open();
      expect(look(first)).toMatchObject({ appearance_json: JSON.stringify({ kind: "plush", id: "blue" }), version: 1 });
      for (const { bot, id } of migrated) {
        expect(look(bot)).toMatchObject({ appearance_json: JSON.stringify({ kind: "plush", id }), version: 8 });
      }
      expect(look(custom)).toEqual(originalCustom);
      expect(look(existing)).toEqual(originalPlush);
      expect(store.customAvatar(upload.id)?.bytes).toEqual(bytes);
    }
  } finally {
    if (store.db.isOpen) store.close();
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
});

it("syncs appearance across sessions, rejects stale/invalid/foreign changes and persists through restart", async () => {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-appearance-fixture-"));
  const provider = await startFakeIdentity();
  const options = { dir: root, key: randomBytes(32), token: "synthetic-bootstrap", memoryRuntime: false as const, identity: { fixtureOrigin: provider.origin } };
  let legacy: Awaited<ReturnType<typeof createPersonalApp>> | undefined;
  let app: Awaited<ReturnType<typeof createWorkspaceService>> | undefined;
  interface Body { token: string; id: string; bots: Array<{ id: string; appearance_json: string | null; appearance_version: number }>; }
  async function request(route: string, token: string, data?: unknown, origin?: string) {
    const res = await fetch(app!.origin + "/api/" + route, { headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", ...(origin ? { Origin: origin } : {}) }, ...(data ? { method: "POST", body: JSON.stringify(data) } : {}) });
    return { status: res.status, body: await res.json() as Body };
  }
  async function login(account: string) {
    const start = await request("auth/start", "", { account, name: "Appearance fixture" });
    expect(start.status).toBe(200);
    const result = await request("auth/respond", "", { ...start.body, password: " synthetic password " });
    expect(result.status).toBe(200); return result.body.token;
  }
  try {
    legacy = await createPersonalApp(options);
    const operator = legacy.store.get("SELECT * FROM user_sessions WHERE id=?", legacy.store.session)!;
    const start = legacy.identity!.start({ account: "owner@example.test", name: "Owner fixture" }, operator);
    const owner = await legacy.identity!.respond({ ...start, password: " synthetic password " }, operator);
    const bot = legacy.store.createBot("Fixture companion");
    await legacy.close(); legacy = undefined;
    app = await createWorkspaceService(options);
    const secondSession = await login("owner@example.test"), other = await login("other@example.test");
    const before = (await request("state", owner.token)).body.bots[0];
    expect(before).toMatchObject({ appearance_json: null, appearance_version: 0 });
    const appearance: Appearance = { kind: "plush", id: "iris" };
    const update = { id: bot, version: 0, appearance };
    expect((await request("bots/appearance", "", update)).status).toBe(401);
    expect((await request("bots/appearance", owner.token, update, "https://foreign.example.test")).status).toBe(403);
    expect((await request("bots/appearance", other, update)).status).toBe(404);
    expect((await request("bots/appearance", owner.token, { ...update, appearance: { kind: "companion", shape: "script", color: "url(https://example.test)" } })).status).toBe(400);
    expect((await request("bots/appearance", owner.token, update)).status).toBe(200);
    const synced = (await request("state", secondSession)).body.bots[0];
    expect(JSON.parse(synced.appearance_json!)).toEqual(appearance);
    expect(synced.appearance_version).toBe(1);
    expect((await request("bots/appearance", secondSession, { ...update, appearance: { kind: "plush", id: "apricot" } })).status).toBe(400);
    expect((await request("state", other)).body.bots).toEqual([]);
    await app.close(); app = undefined;
    app = await createWorkspaceService(options);
    expect((await request("state", secondSession)).body.bots[0]).toMatchObject(synced);
    expect((await request("bots/appearance", secondSession, { ...update, version: 1, appearance: { kind: "plush", id: "apricot" } })).status).toBe(200);
    expect(JSON.parse((await request("state", owner.token)).body.bots[0].appearance_json!)).toEqual({ kind: "plush", id: "apricot" });
    const savedFirst = (await request("state", owner.token)).body.bots.find((item) => item.id === bot)!;
    const invalid = await request("bots", owner.token, { name: "Invalid creation fixture", appearance: { kind: "q", id: "missing" } });
    expect(invalid.status).toBe(400);
    expect((await request("state", secondSession)).body.bots.map((item) => item.id)).toEqual([bot]);
    const initialLook: Appearance = { kind: "plush", id: "green" };
    const added = await request("bots", owner.token, { name: "Plush appearance fixture", instructions: "Synthetic avatar check", appearance: initialLook });
    expect(added.status).toBe(200);
    const secondBot = added.body.id;
    const created = (await request("state", secondSession)).body.bots.find((item) => item.id === secondBot)!;
    expect(JSON.parse(created.appearance_json!)).toEqual(initialLook);
    expect(created.appearance_version).toBe(1);
    let version = created.appearance_version;
    expect((await request("bots/appearance", owner.token, { id: secondBot, version, appearance: { kind: "plush", id: "https://foreign.example.test/avatar.svg" } })).status).toBe(400);
    for (const id of plushIds) {
      expect((await request("bots/appearance", owner.token, { id: secondBot, version, appearance: { kind: "plush", id } })).status).toBe(200);
      version++;
      const saved = (await request("state", secondSession)).body.bots.find((item) => item.id === secondBot)!;
      expect(JSON.parse(saved.appearance_json!)).toEqual({ kind: "plush", id });
      expect(saved.appearance_version).toBe(version);
    }
    const savedSecond = (await request("state", secondSession)).body.bots.find((item) => item.id === secondBot)!;
    expect((await request("bots/appearance", secondSession, { id: secondBot, version: 0, appearance: { kind: "plush", id: "petal" } })).status).toBe(400);
    await app.close(); app = undefined;
    app = await createWorkspaceService(options);
    const afterRestart = (await request("state", secondSession)).body.bots;
    expect(afterRestart.find((item) => item.id === secondBot)).toMatchObject(savedSecond);
    expect(afterRestart.find((item) => item.id === bot)).toMatchObject(savedFirst);
    expect((await request("bots/appearance", secondSession, { id: secondBot, version, appearance })).status).toBe(200);
    expect(JSON.parse((await request("state", owner.token)).body.bots.find((item) => item.id === secondBot)!.appearance_json!)).toEqual(appearance);
  } finally {
    await app?.close(); await legacy?.close(); await provider.close();
    if (path.dirname(root).toLowerCase() === os.tmpdir().toLowerCase() && path.basename(root).startsWith("nex-appearance-fixture-")) rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
}, 60_000);

it("uploads, isolates, persists and cleans up custom assistant avatars up to 10 MB", async () => {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-custom-avatar-fixture-"));
  const provider = await startFakeIdentity();
  const options = { dir: root, key: randomBytes(32), token: "synthetic-bootstrap", memoryRuntime: false as const, identity: { fixtureOrigin: provider.origin } };
  let legacy: Awaited<ReturnType<typeof createPersonalApp>> | undefined;
  let app: Awaited<ReturnType<typeof createWorkspaceService>> | undefined;
  async function request(route: string, token: string, data?: unknown) {
    const res = await fetch(app!.origin + "/api/" + route, {
      headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
      ...(data !== undefined ? { method: "POST", body: JSON.stringify(data) } : {}),
    });
    return { status: res.status, body: await res.json() as Record<string, unknown> };
  }
  async function login(account: string) {
    const start = await request("auth/start", "", { account, name: "Custom avatar fixture" });
    expect(start.status).toBe(200);
    const result = await request("auth/respond", "", { ...start.body, password: " synthetic password " });
    expect(result.status).toBe(200);
    return String(result.body.token);
  }
  const pngBytes = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82]);
  const jpgBytes = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0, 16, 74, 70, 73, 70]);
  const webpBytes = Buffer.from([0x52, 0x49, 0x46, 0x46, 0x10, 0, 0, 0, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x20]);
  const gifBytes = Buffer.from("GIF89a\x01\x00\x01\x00\x00\x00\x00;", "binary");
  try {
    legacy = await createPersonalApp(options);
    const operator = legacy.store.get("SELECT * FROM user_sessions WHERE id=?", legacy.store.session)!;
    const start = legacy.identity!.start({ account: "owner@example.test", name: "Owner fixture" }, operator);
    const owner = await legacy.identity!.respond({ ...start, password: " synthetic password " }, operator);
    const bot = legacy.store.createBot("Custom avatar companion");
    await legacy.close(); legacy = undefined;
    app = await createWorkspaceService(options);
    const secondSession = await login("owner@example.test");
    const other = await login("other@example.test");

    // Reject unauthenticated, non-image, SVG, invalid base64, and >10 MB payloads.
    expect((await request("bots/avatars", "", { data: pngBytes.toString("base64") })).status).toBe(401);
    expect((await request("bots/avatars", owner.token, { data: "" })).status).toBe(400);
    expect((await request("bots/avatars", owner.token, { data: "not-base64!" })).status).toBe(400);
    expect((await request("bots/avatars", owner.token, { data: Buffer.from("<svg xmlns='http://www.w3.org/2000/svg'/>").toString("base64") })).status).toBe(400);
    const oversized = Buffer.alloc(CUSTOM_AVATAR_MAX_BYTES + 1, 0);
    pngBytes.copy(oversized, 0);
    expect((await request("bots/avatars", owner.token, { data: oversized.toString("base64") })).status).toBe(400);

    // Accept PNG, JPEG, WebP and GIF.
    for (const [bytes, expectedMime] of [[pngBytes, "image/png"], [jpgBytes, "image/jpeg"], [webpBytes, "image/webp"], [gifBytes, "image/gif"]] as const) {
      const uploaded = await request("bots/avatars", owner.token, { data: bytes.toString("base64") });
      expect(uploaded.status).toBe(200);
      expect(uploaded.body.mime).toBe(expectedMime);
      expect(uploaded.body.size).toBe(bytes.length);
      expect(uploaded.body.url).toBe(`/api/bots/avatars/${String(uploaded.body.id)}`);
    }

    // Upload a custom PNG and verify authenticated fetch, headers, and account isolation.
    const uploaded = await request("bots/avatars", owner.token, { data: pngBytes.toString("base64") });
    expect(uploaded.status).toBe(200);
    const avatarId = String(uploaded.body.id);
    const avatarUrl = `${app.origin}/api/bots/avatars/${avatarId}`;
    expect((await fetch(avatarUrl)).status).toBe(401);
    expect((await fetch(avatarUrl, { headers: { Authorization: `Bearer ${other}` } })).status).toBe(404);
    const fetched = await fetch(avatarUrl, { headers: { Authorization: `Bearer ${secondSession}` } });
    expect(fetched.status).toBe(200);
    expect(fetched.headers.get("content-type")).toBe("image/png");
    expect(fetched.headers.get("cache-control")).toBe("private, max-age=31536000, immutable");
    expect(fetched.headers.get("x-content-type-options")).toBe("nosniff");
    expect(Buffer.from(await fetched.arrayBuffer())).toEqual(pngBytes);

    // Reject foreign / nonexistent / malformed custom avatar IDs.
    expect((await request("bots/appearance", owner.token, { id: bot, version: 0, appearance: { kind: "custom", id: "https://example.test/x.png" } })).status).toBe(400);
    expect((await request("bots/appearance", owner.token, { id: bot, version: 0, appearance: { kind: "custom", id: "missing_avatar_id" } })).status).toBe(400);
    expect((await request("bots", other, { name: "Foreign bot", appearance: { kind: "custom", id: avatarId } })).status).toBe(400);

    // Apply custom avatar to existing bot and create another bot with a custom avatar.
    expect((await request("bots/appearance", owner.token, { id: bot, version: 0, appearance: { kind: "custom", id: avatarId } })).status).toBe(200);
    const secondUpload = await request("bots/avatars", owner.token, { data: jpgBytes.toString("base64") });
    const createdBot = await request("bots", owner.token, { name: "New custom avatar bot", appearance: { kind: "custom", id: String(secondUpload.body.id) } });
    expect(createdBot.status).toBe(200);

    const initial = (await request("state", owner.token)).body.userAvatar;
    expect(initial).toMatchObject({ appearance: { kind: "preset" }, animated: true, version: 0 });
    expect((await request("state?view=workspace", secondSession)).body.userAvatar).toEqual(initial);
    const gif = "R0lGODlhAgACAIEAAP8AAAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQACgAAACwAAAAAAgACAAAIBgABCAQQEAAh+QQBFAABACwAAAAAAgACAIEAAP8AAAAAAAAAAAAIBgABCAQQEAA7";
    const photo = await request("bots/avatars", owner.token, { data: gif });
    const choice = { appearance: { kind: "custom", id: photo.body.id }, animated: true, version: 0 };
    expect((await request("user/avatar", "", choice)).status).toBe(401);
    expect((await request("user/avatar", other, choice)).status).toBe(400);
    expect((await request("user/avatar", owner.token, { ...choice, animated: "false" })).status).toBe(400);
    expect((await request("user/avatar", owner.token, { ...choice, appearance: { kind: "custom", id: avatarId } })).status).toBe(400); // truncated PNG
    expect((await request("user/avatar", owner.token, choice)).body).toEqual({ ...choice, version: 1 });
    expect((await request("user/avatar", secondSession, choice)).status).toBe(400);
    expect((await request("state", other)).body.userAvatar).toMatchObject({ version: 0 });
    expect((await request("bots", owner.token, { name: "Shared image", appearance: choice.appearance })).status).toBe(200);

    // Survives Core restart.
    await app.close(); app = undefined;
    app = await createWorkspaceService(options);
    const afterRestart = await fetch(`${app.origin}/api/bots/avatars/${avatarId}`, { headers: { Authorization: `Bearer ${secondSession}` } });
    expect(afterRestart.status).toBe(200);
    expect(Buffer.from(await afterRestart.arrayBuffer())).toEqual(pngBytes);
    expect((await request("state", secondSession)).body.userAvatar).toEqual({ ...choice, version: 1 });
    const preset = { appearance: { kind: "preset", id: "beat" }, version: 1 };
    expect((await request("user/avatar", secondSession, { ...preset, appearance: { kind: "preset", id: "star" } })).status).toBe(400);
    expect((await request("user/avatar", secondSession, preset)).body).toEqual({ ...preset, animated: true, version: 2 });
    const sharedPhoto = await fetch(app.origin + String(photo.body.url), { headers: { Authorization: `Bearer ${owner.token}` } });
    expect(Buffer.from(await sharedPhoto.arrayBuffer()).toString("base64")).toBe(gif);

    // Switching away deletes the now-unreferenced custom avatar.
    expect((await request("bots/appearance", owner.token, { id: bot, version: 1, appearance: { kind: "plush", id: "blue" } })).status).toBe(200);
    expect((await fetch(`${app.origin}/api/bots/avatars/${avatarId}`, { headers: { Authorization: `Bearer ${secondSession}` } })).status).toBe(404);
  } finally {
    await app?.close(); await legacy?.close(); await provider.close();
    if (path.dirname(root).toLowerCase() === os.tmpdir().toLowerCase() && path.basename(root).startsWith("nex-custom-avatar-fixture-")) rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
}, 60_000);
