import { COMPUTER_STREAM_PATH } from "../../shared/computer-preview.ts";
import { DICTATION_PATH } from "../../shared/dictation.ts";
import { createHmac, randomBytes } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { createPersonalApp, type AppOptions } from "./index.ts";
import { SITE_PREFIX } from "./cli-agents/files.ts";
import type { DictationConcurrencyLimit } from "./dictation/stream.ts";
import { hash } from "./store.ts";
import { IdentityError } from "./identity-provider.ts";
import { requestBody } from "./http-body.ts";
import { FeishuWorkspaceRouter } from "./feishu/workspace-router.ts";
import { feishuScanToken } from "./feishu/module.ts";
import { GOOGLE_CALLBACK } from "./gmail-provider.ts";
import { GITHUB_CALLBACK } from "./github-provider.ts";
import { CLI_STREAM_PATH } from "./upgrade.ts";
import { cliImageId } from "../../shared/cli-images.ts";

type App = Awaited<ReturnType<typeof createPersonalApp>>;

/** One endpoint, separate Core databases. The original database stays in place. */
export async function createWorkspaceService(options: AppOptions) {
  if (options.identity === false) throw new Error("账号工作区必须启用 NexorAI 登录");
  const dictationGlobalLimit: DictationConcurrencyLimit = { active: 0, max: 8 };
  const primary = await createPersonalApp({ ...options, hostDevice: false, accountWorkspaces: true, isAdmin: true, dictationGlobalLimit });
  const workspaces = new Map<string, App>(), pending = new Map<string, Promise<App>>();
  const deleting = new Set<string>(), retiring = new Set<Promise<void>>();
  const directory = path.join(options.dir, "account-workspaces");
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  // Deleted accounts: `<key>.json` is the deletion intent, `<key>/` the moved workspace awaiting removal.
  const trash = path.join(options.dir, "deleted-workspaces");
  mkdirSync(trash, { recursive: true, mode: 0o700 });
  const publicCoreId = String(primary.store.get("SELECT core_id FROM workspaces")!.core_id);
  const issuer = String(primary.identity!.configuration()!.base_url);
  const workspaceKey = (subject: string) => hash(JSON.stringify([issuer, subject]));
  let closing = false;
  let shutdown: Promise<void> | undefined;
  let channelsReady = false;
  const apps = () => [primary, ...workspaces.values()];
  const sessionRoutes = new Map<string, App>();
  function workspaceForSession(token: string) {
    if (!token || token.length > 200) return undefined;
    const digest = hash(token);
    const owns = (app: App) => app.store.get("SELECT id FROM user_sessions WHERE token_hash=?", digest);
    // Reuse the route learned while opening the chat. The selected workspace still authorizes the request.
    const cached = sessionRoutes.get(digest);
    if (cached && owns(cached)) return cached;
    if (cached) sessionRoutes.delete(digest);
    const target = apps().find(app => app !== cached && owns(app));
    if (target) {
      sessionRoutes.set(digest, target);
      if (sessionRoutes.size > 512) sessionRoutes.delete(sessionRoutes.keys().next().value!);
    }
    return target;
  }
  const feishuRouter=new FeishuWorkspaceRouter(primary.store,apps);
  feishuRouter.setSharedApp(options.sharedFeishuAppId ?? options.stock?.managedAppId ?? process.env.NEX_CORE_STOCK_FEISHU_APP_ID);
  function installChannels(app:App) {
    app.wecom.otherWorkspaces = () => apps().filter(other => other !== app).map(other => other.wecom);
    // A device signing into a different account after an offline logout must stop receiving the old account's alerts.
    if (app.push) app.push.otherWorkspaces = () => apps().filter(other => other !== app).map(other => other.store);
    feishuRouter.install(app);
    app.setFeishuAccounts((action,data)=> action==='list'?feishuRouter.appsFor(app):action==='bind'?feishuRouter.startBinding(app,data):action==='unbind'?feishuRouter.unbind(app,data):feishuRouter.claim(app,data));
  }
  installChannels(primary);
  const feishuRecovery=setInterval(()=>{if(!closing)void feishuRouter.recover();},1000);feishuRecovery.unref();
  function existingSubject(app: App) {
    return app.store.get("SELECT e.subject FROM external_identities e JOIN identity_provider p ON p.external_identity_id=e.id WHERE e.issuer=? AND e.status='active'", issuer)?.subject;
  }
  type Intent = { key: string; subject?: string; at: number; objects?: string[] };
  const intentFile = (key: string) => path.join(trash, key + ".json");
  const writeIntent = (intent: Intent) => writeFileSync(intentFile(intent.key), JSON.stringify(intent), { mode: 0o600 });
  function readIntent(key: string): Intent | undefined {
    try {
      if (!existsSync(intentFile(key))) return undefined;
      return JSON.parse(readFileSync(intentFile(key), "utf8")) as Intent;
    } catch { return undefined; }
  }
  function mergeObjects(...lists: Array<readonly string[] | undefined>): string[] {
    const merged = new Set<string>();
    for (const list of lists) {
      if (!list) continue;
      for (const item of list) if (typeof item === "string" && item) merged.add(item);
    }
    return [...merged];
  }
  function collectObjectsFromStore(store: App["store"]): string[] {
    const keys: string[] = [];
    for (const table of ["attachment_objects", "cli_agent_images", "bot_lifecycle_objects"]) {
      try {
        for (const row of store.all(`SELECT object_key FROM ${table} WHERE object_key IS NOT NULL AND object_key<>''`)) {
          keys.push(String(row.object_key));
        }
      } catch { /* table may not exist in older workspace schema */ }
    }
    return mergeObjects(keys);
  }
  function collectObjectsFromClosedDb(workspaceDir: string): string[] {
    const dbPath = path.join(workspaceDir, "core.db");
    if (!existsSync(dbPath)) return [];
    const keys: string[] = [];
    let db: DatabaseSync | undefined;
    try {
      db = new DatabaseSync(dbPath, { readOnly: true });
      for (const table of ["attachment_objects", "cli_agent_images", "bot_lifecycle_objects"]) {
        try {
          const rows = db.prepare(`SELECT object_key FROM ${table} WHERE object_key IS NOT NULL AND object_key<>''`).all() as Array<{ object_key?: unknown }>;
          for (const row of rows) if (typeof row.object_key === "string" && row.object_key) keys.push(row.object_key);
        } catch { /* table may not exist */ }
      }
    } catch { /* database may already be unreadable */ }
    finally { try { db?.close(); } catch { /* ignore */ } }
    return mergeObjects(keys);
  }
  function moveToTrash(key: string) {
    const source = path.join(directory, key);
    if (!existsSync(source)) return;
    let destination = path.join(trash, key);
    if (existsSync(destination)) destination = path.join(trash, `${key}.${Date.now()}.${randomBytes(4).toString("hex")}`);
    renameSync(source, destination);
  }
  async function load(key: string) {
    if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
    if (deleting.has(key) || existsSync(intentFile(key))) throw new IdentityError(410, "该账号正在注销，请稍后重试");
    const existing = workspaces.get(key); if (existing) return existing;
    const inFlight = pending.get(key); if (inFlight) return inFlight;
    if (options.maxWorkspaces && workspaces.size + pending.size >= options.maxWorkspaces) throw new IdentityError(503, "工作区容量已满，请联系服务管理员");
    const promise = (async () => {
      const dir = path.join(directory, key);
      // Subject-derived directory names are server-owned; never accept a path from HTTP.
      const keyMaterial = createHmac("sha256", options.key).update("nexbot-workspace-v1:" + key).digest();
      // Every workspace has its own authenticated stream handler and borrows the Core's recognizer.
      const app = await createPersonalApp({ ...options, dictationProvider: primary.dictation.provider ?? null, dictationGlobalLimit, dir, key: keyMaterial, token: randomBytes(32).toString("base64url"),
        listen: false, serviceOrigin: primary.origin, publicCoreId, hostDevice: false, accountWorkspaces: true, isAdmin: false });
      const subject = existingSubject(app);
      if (subject && workspaceKey(String(subject)) !== key) { await app.close(); throw new Error("工作区身份索引不一致"); }
      if (deleting.has(key) || existsSync(intentFile(key))) { await app.close(); throw new IdentityError(410, "该账号正在注销，请稍后重试"); }
      // Only additional accounts can be deleted from a client; the owner's workspace has no hook and refuses.
      app.identity!.prepareAccountDelete = (deletingSubject) => {
        if (deleting.has(key)) throw new IdentityError(409, "该账号正在注销，请勿重复操作");
        deleting.add(key);
        const prev = readIntent(key);
        const objects = mergeObjects(prev?.objects, collectObjectsFromStore(app.store));
        writeIntent({ key, subject: deletingSubject || prev?.subject, at: Date.now(), objects });
      };
      app.identity!.cancelAccountDelete = (keepIntent = false) => {
        if (!keepIntent) rmSync(intentFile(key), { force: true });
        deleting.delete(key);
      };
      app.identity!.onAccountDeleted = () => retire(key, app);
      workspaces.set(key, app); installChannels(app);
      if (channelsReady) { app.feishu.start(); app.wecom.start(); }
      return app;
    })();
    pending.set(key, promise);
    try { return await promise; } finally { pending.delete(key); }
  }
  /** Turns off this account's bindings, group claims and pending bind codes for the shared Feishu app. */
  function forgetFeishu(subject: string | undefined) {
    if (!subject) return;
    try {
      primary.store.transaction(() => {
        primary.store.run("UPDATE feishu_account_bindings SET enabled=0,version=version+1 WHERE issuer=? AND subject=? AND enabled=1", issuer, subject);
        primary.store.run("DELETE FROM feishu_group_claims WHERE issuer=? AND subject=?", issuer, subject);
        primary.store.run("DELETE FROM feishu_account_codes WHERE issuer=? AND subject=? AND consumed_at IS NULL", issuer, subject);
      });
    } catch { /* best effort: the workspace that served these bindings is closing anyway */ }
  }
  /**
   * After the user center deleted the account (its sessions are already revoked):
   * record the intent first so a restart finishes the job, then revoke what only the
   * open workspace can (connector grants, Feishu bindings), close it, re-harvest any
   * newly flushed objects, move its directory aside and remove the data in the background.
   */
  function retire(key: string, app: App) {
    deleting.add(key);
    const prev = readIntent(key);
    const subject = (app.store.get("SELECT e.subject FROM external_identities e JOIN identity_provider p ON p.external_identity_id=e.id")?.subject as string | undefined) ?? prev?.subject;
    const intent: Intent = { key, subject, at: prev?.at ?? Date.now(), objects: mergeObjects(prev?.objects, collectObjectsFromStore(app.store)) };
    writeIntent(intent);
    forgetFeishu(subject);
    workspaces.delete(key);
    for (const [digest, target] of sessionRoutes) if (target === app) sessionRoutes.delete(digest);
    // Let the deletion reply leave the workspace before it closes, while tracking retirement for clean shutdown.
    const task = (async () => {
      await new Promise<void>((resolve) => setImmediate(resolve));
      try {
        intent.objects = mergeObjects(intent.objects, collectObjectsFromStore(app.store));
        writeIntent(intent);
      } catch { /* objects stay in storage */ }
      try {
        for (const row of app.store.all("SELECT * FROM personal_connectors WHERE provider IN ('gmail','github') AND credential IS NOT NULL")) {
          await app.connectors.oauth.disconnect(row).catch(() => {});
        }
      } catch { /* grants expire upstream */ }
      await app.close().catch(() => {});
      try {
        intent.objects = mergeObjects(intent.objects, collectObjectsFromClosedDb(path.join(directory, key)));
        writeIntent(intent);
      } catch { /* keep previously collected objects */ }
      try { moveToTrash(key); } catch { /* startup recovery will finish moving it */ }
      deleting.delete(key);
      await sweep();
    })().catch(() => {
      deleting.delete(key);
    }).finally(() => {
      retiring.delete(task);
    });
    retiring.add(task);
  }
  let sweeping: Promise<void> | undefined;
  let sweepAgain = false;
  /** Removes moved workspaces and their stored objects; anything that fails stays for the next sweep. */
  function sweep() {
    if (sweeping) { sweepAgain = true; return sweeping; }
    sweeping = (async () => {
      do {
        sweepAgain = false;
        for (const name of readdirSync(trash)) {
          const key = name.slice(0, 64);
          if (!/^[a-f0-9]{64}\.json$/.test(name) || workspaces.has(key) || pending.has(key) || deleting.has(key) || existsSync(path.join(directory, key))) continue;
          let intent: Intent;
          try { intent = JSON.parse(readFileSync(intentFile(key), "utf8")) as Intent; } catch { intent = { key, at: Date.now() }; }
          const remaining: string[] = [];
          for (const object of intent.objects ?? []) { try { await options.attachmentObjects?.delete?.(object); } catch { remaining.push(object); } }
          if (remaining.length) { writeIntent({ ...intent, objects: remaining }); continue; }
          for (const trashEntry of readdirSync(trash)) {
            if (trashEntry === key || (trashEntry.startsWith(key + ".") && trashEntry !== key + ".json")) {
              rmSync(path.join(trash, trashEntry), { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
            }
          }
          rmSync(intentFile(key), { force: true });
        }
      } while (sweepAgain && !closing);
    })().catch(() => {}).finally(() => { sweeping = undefined; });
    return sweeping;
  }
  const sweeper = setInterval(() => { if (!closing) void sweep(); }, 60 * 60_000); sweeper.unref();
  function closeService() {
    if (shutdown) return shutdown;
    closing = true;
    clearInterval(feishuRecovery); clearInterval(sweeper);
    shutdown = (async () => {
      await Promise.allSettled(pending.values());
      await Promise.allSettled(retiring);
      const closed = await Promise.allSettled([...workspaces.values()].map(app => app.close()));
      await Promise.allSettled(retiring);
      if (sweeping) await sweeping.catch(() => {});
      // The primary owns the configured transport. Drain all the borrowing workspaces first.
      await primary.close();
      const failed = closed.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    })();
    return shutdown;
  }
  try {
    // A restart after an account deletion: never reopen that workspace; finish harvesting objects and moving it aside.
    for (const name of readdirSync(trash)) {
      if (!/^[a-f0-9]{64}\.json$/.test(name)) continue;
      const key = name.slice(0, 64);
      const existingIntent = readIntent(key) ?? { key, at: Date.now() };
      forgetFeishu(existingIntent.subject);
      const liveDir = path.join(directory, key);
      if (existsSync(liveDir)) {
        const objects = mergeObjects(existingIntent.objects, collectObjectsFromClosedDb(liveDir));
        writeIntent({ ...existingIntent, objects });
        moveToTrash(key);
      }
    }
    void sweep();
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (!/^[a-f0-9]{64}$/.test(entry.name) || !entry.isDirectory() || lstatSync(path.join(directory, entry.name)).isSymbolicLink()) throw new Error("工作区目录无效");
      if (existsSync(intentFile(entry.name))) {
        moveToTrash(entry.name);
        continue;
      }
      await load(entry.name);
    }
    primary.feishu.start();
    channelsReady = true;
    for (const app of workspaces.values()) app.feishu.start();
    for (const app of apps()) app.wecom.start();
    primary.finance.routeGrant = async (grant) => {
      if (closing || grant.issuer !== issuer) throw new IdentityError(403, "金融账号的签发方不匹配");
      const target = existingSubject(primary) === grant.subject ? primary : await load(workspaceKey(grant.subject));
      if (closing) throw new IdentityError(503, "服务正在重启");
      const session = await target.finance.accept(grant, () => target.agents.finance().botId, target !== primary);
      target.runtime.startRecovered(); target.changed(); return session;
    };
    primary.identity!.routeVerified = async (upstream, client) => {
      if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
      const target = existingSubject(primary) === upstream.subject ? primary : await load(workspaceKey(upstream.subject));
      if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
      const login = target.identity!.acceptVerified(upstream, client);
      target.runtime.startRecovered(); target.changed(); return login;
    };
    primary.setRequestRouter(async (request, response) => {
      if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
      const route = new URL(request.url ?? "/", primary.origin).pathname;
      const monitorId = request.method === "POST" && /^\/hooks\/github\/([0-9a-f-]{36})$/i.exec(route)?.[1];
      if (monitorId) {
        const target = apps().find(app => app.store.get("SELECT 1 FROM personal_connector_monitors WHERE id=?", monitorId));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response);
        return true;
      }
      const scanToken = feishuScanToken(route);
      if (scanToken) {
        const target = apps().find(app => app.feishu.registrationTarget(scanToken));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if ((route === GOOGLE_CALLBACK || route === GITHUB_CALLBACK) && request.method === "GET") {
        const state = new URL(request.url!, primary.origin).searchParams.get("state") ?? "";
        const target = apps().find((app) => app.connectors.oauth.ownsState(state));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      // All password challenges belong to the endpoint, regardless of old cookies.
      const fileId = (request.method === "GET" || request.method === "HEAD") ? cliImageId(route) : undefined;
      if (fileId && new URL(request.url!, primary.origin).searchParams.has("ticket")) {
        const target = apps().find((app) => app.store.get("SELECT id FROM cli_agent_images WHERE id=? AND published=1", fileId));
        if (target && target !== primary) { await target.handleRequest(request, response); return true; }
      }
      if ((request.method === "GET" || request.method === "HEAD") && route.startsWith(SITE_PREFIX)) {
        const target = apps().find((app) => app.cliRoutes.files.ownsSite(route));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if (route === "/api/devices/claim" && request.method === "POST") {
        // A Linux pairing code is spent in the workspace that issued it; the claim carries no session.
        const code = (await requestBody(request)).code;
        const target = apps().find((app) => app.gateway.ownsPairingCode(code));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if (["/api/auth/start", "/api/auth/respond", "/api/auth/poll", "/api/auth/callback", "/api/client/identity", "/api/client/downloads", "/api/client/update"].includes(route) || route.startsWith("/api/client/installer/") || !route.startsWith("/api/")) return false;
      let token = request.headers.authorization?.replace(/^Bearer /, "") ?? request.headers.cookie?.split(";").map((part) => part.trim()).find((part) => part.startsWith("nex="))?.slice(4) ?? "";
      if (route === "/api/session" && request.method === "POST") token = String((await requestBody(request)).token ?? "");
      const target = workspaceForSession(token);
      if (!target || target === primary) return false;
      // The chosen Core still checks expiry, revocation, membership and upstream status.
      await target.handleRequest(request, response); return true;
    });
    primary.server.removeListener("upgrade", primary.handleUpgrade);
    primary.server.on("upgrade", (request, socket, head) => {
      const bearer = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
      const pathname = (request.url ?? "").split("?")[0];
      if (pathname === CLI_STREAM_PATH || request.url === DICTATION_PATH || pathname === COMPUTER_STREAM_PATH) {
        // Browser streams use the nex cookie. The workspace owning that session authenticates the upgrade.
        if (closing) { socket.destroy(); return; }
        const token = bearer || request.headers.cookie?.split(";").map((part) => part.trim()).find((part) => part.startsWith("nex="))?.slice(4) || "";
        const target = workspaceForSession(token);
        (target ?? primary).handleUpgrade(request, socket, head);
        return;
      }
      const token = bearer;
      if (closing || !token || token.length > 200) { socket.destroy(); return; }
      const digest = hash(token);
      const target = apps().find((app) => app.store.get("SELECT id FROM device_credentials WHERE access_hash=? AND status='active' AND access_expires_at>?", digest, Date.now()));
      if (!target) { socket.destroy(); return; }
      target.gateway.handleUpgrade(request, socket, head);
    });
    primary.dictation.provider?.warmup?.();
    return { ...primary, workspaces, feishuRouter, close: closeService };
  } catch (error) {
    await closeService(); throw error;
  }
}
