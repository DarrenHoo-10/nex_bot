import { COMPUTER_STREAM_PATH } from "../../shared/computer-preview.ts";
import { DICTATION_PATH } from "../../shared/dictation.ts";
import { createHmac, randomBytes } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { createPersonalApp, type AppOptions } from "./index.ts";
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
  const primary = await createPersonalApp({ ...options, hostDevice: false, accountWorkspaces: true, isAdmin: true });
  const workspaces = new Map<string, App>(), pending = new Map<string, Promise<App>>();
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
    if (app.push) app.push.onRegistered = (tokenHash, deviceId) => {
      for (const other of apps()) if (other !== app) {
        other.store.run("DELETE FROM apns_devices WHERE token_hash=? AND device_id=?", tokenHash, deviceId);
      }
    };
    feishuRouter.install(app);
    app.setFeishuAccounts((action,data)=> action==='list'?feishuRouter.appsFor(app):action==='bind'?feishuRouter.startBinding(app,data):action==='unbind'?feishuRouter.unbind(app,data):feishuRouter.claim(app,data));
  }
  installChannels(primary);
  const feishuRecovery=setInterval(()=>{if(!closing)void feishuRouter.recover();},1000);feishuRecovery.unref();
  function existingSubject(app: App) {
    return app.store.get("SELECT e.subject FROM external_identities e JOIN identity_provider p ON p.external_identity_id=e.id WHERE e.issuer=? AND e.status='active'", issuer)?.subject;
  }
  async function load(key: string) {
    if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
    const existing = workspaces.get(key); if (existing) return existing;
    const inFlight = pending.get(key); if (inFlight) return inFlight;
    if (options.maxWorkspaces && workspaces.size + pending.size >= options.maxWorkspaces) throw new IdentityError(503, "工作区容量已满，请联系服务管理员");
    const promise = (async () => {
      const dir = path.join(directory, key);
      // Subject-derived directory names are server-owned; never accept a path from HTTP.
      const keyMaterial = createHmac("sha256", options.key).update("nexbot-workspace-v1:" + key).digest();
      // Every workspace has its own authenticated stream handler and borrows the Core's recognizer.
      const app = await createPersonalApp({ ...options, dictationProvider: primary.dictation.provider ?? null, dir, key: keyMaterial, token: randomBytes(32).toString("base64url"),
        listen: false, serviceOrigin: primary.origin, publicCoreId, hostDevice: false, accountWorkspaces: true, isAdmin: false });
      const subject = existingSubject(app);
      if (subject && workspaceKey(String(subject)) !== key) { await app.close(); throw new Error("工作区身份索引不一致"); }
      // Only additional accounts can be deleted from a client; the owner's workspace has no hook and refuses.
      app.identity!.onAccountDeleted = () => retire(key, app);
      workspaces.set(key, app); installChannels(app); app.feishu.start(); if (channelsReady) app.wecom.start(); return app;
    })();
    pending.set(key, promise);
    try { return await promise; } finally { pending.delete(key); }
  }
  type Intent = { key: string; subject?: string; at: number; objects?: string[] };
  const intentFile = (key: string) => path.join(trash, key + ".json");
  const writeIntent = (intent: Intent) => writeFileSync(intentFile(intent.key), JSON.stringify(intent), { mode: 0o600 });
  /** Turns off this account's bindings to the shared Feishu app; no other account inherits them. */
  function forgetFeishu(subject: string | undefined) {
    try { if (subject) primary.store.run("UPDATE feishu_account_bindings SET enabled=0,version=version+1 WHERE issuer=? AND subject=? AND enabled=1", issuer, subject); }
    catch { /* best effort: the workspace that served these bindings is closing anyway */ }
  }
  /**
   * After the user center deleted the account (its sessions are already revoked):
   * record the intent first so a restart finishes the job, then revoke what only the
   * open workspace can (connector grants, Feishu bindings), close it, move its
   * directory aside and remove the data in the background.
   */
  function retire(key: string, app: App) {
    const subject = app.store.get("SELECT e.subject FROM external_identities e JOIN identity_provider p ON p.external_identity_id=e.id")?.subject as string | undefined;
    const intent: Intent = { key, subject, at: Date.now() };
    writeIntent(intent);
    forgetFeishu(subject);
    workspaces.delete(key);
    for (const [digest, target] of sessionRoutes) if (target === app) sessionRoutes.delete(digest);
    // Let the deletion reply leave the workspace before it closes.
    // Each cleanup step is best effort; closing and moving the workspace always happen.
    setImmediate(() => void (async () => {
      try { intent.objects = app.store.all("SELECT object_key FROM attachment_objects").map((row) => String(row.object_key)); writeIntent(intent); } catch { /* objects stay in storage */ }
      try { for (const row of app.store.all("SELECT * FROM personal_connectors WHERE provider IN ('gmail','github') AND credential IS NOT NULL")) await app.connectors.oauth.disconnect(row).catch(() => {}); } catch { /* grants expire upstream */ }
      await app.close().catch(() => {});
      if (existsSync(path.join(directory, key))) renameSync(path.join(directory, key), path.join(trash, key));
      await sweep();
    })().catch(() => {}));
  }
  let sweeping: Promise<void> | undefined;
  /** Removes moved workspaces and their stored objects; anything that fails stays for the next sweep. */
  function sweep() {
    sweeping ??= (async () => {
      for (const name of readdirSync(trash)) {
        const key = name.slice(0, 64);
        if (!/^[a-f0-9]{64}\.json$/.test(name) || workspaces.has(key) || pending.has(key) || existsSync(path.join(directory, key))) continue;
        let intent: Intent;
        try { intent = JSON.parse(readFileSync(intentFile(key), "utf8")) as Intent; } catch { intent = { key, at: Date.now() }; }
        const remaining: string[] = [];
        for (const object of intent.objects ?? []) { try { await options.attachmentObjects?.delete?.(object); } catch { remaining.push(object); } }
        if (remaining.length) { writeIntent({ ...intent, objects: remaining }); continue; }
        rmSync(path.join(trash, key), { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
        rmSync(intentFile(key), { force: true });
      }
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
      const closed = await Promise.allSettled([...workspaces.values()].map(app => app.close()));
      // The primary owns the configured transport. Drain all the borrowing workspaces first.
      await primary.close();
      const failed = closed.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    })();
    return shutdown;
  }
  try {
    // A restart after an account deletion: never reopen that workspace; finish moving it aside.
    for (const name of readdirSync(trash)) {
      if (!/^[a-f0-9]{64}\.json$/.test(name)) continue;
      const key = name.slice(0, 64);
      try { forgetFeishu((JSON.parse(readFileSync(intentFile(key), "utf8")) as Intent).subject); } catch { /* the binding cleanup is best effort */ }
      if (existsSync(path.join(directory, key)) && !existsSync(path.join(trash, key))) renameSync(path.join(directory, key), path.join(trash, key));
    }
    void sweep();
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (!/^[a-f0-9]{64}$/.test(entry.name) || !entry.isDirectory() || lstatSync(path.join(directory, entry.name)).isSymbolicLink()) throw new Error("工作区目录无效");
      await load(entry.name);
    }
    primary.feishu.start(); channelsReady = true; for (const app of apps()) app.wecom.start();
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
      if (route === "/api/devices/claim" && request.method === "POST") {
        // A Linux pairing code is spent in the workspace that issued it; the claim carries no session.
        const code = (await requestBody(request)).code;
        const target = apps().find((app) => app.gateway.ownsPairingCode(code));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if (["/api/auth/start", "/api/auth/respond", "/api/auth/poll", "/api/auth/callback"].includes(route) || !route.startsWith("/api/")) return false;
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
