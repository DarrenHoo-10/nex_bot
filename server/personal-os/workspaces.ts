import { COMPUTER_STREAM_PATH } from "../../shared/computer-preview.ts";
import { DICTATION_PATH } from "../../shared/dictation.ts";
import { createHmac, randomBytes, timingSafeEqual } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { chmodSync, realpathSync } from "node:fs";
import { configuredDictationProvider } from "./dictation/configuration.ts";
import { NEX_USER_ORIGIN, type UpstreamSession } from "./identity-provider.ts";
import type { VerifiedLoginOptions } from "./identity.ts";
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
import { refuseUpgrade } from "./owner-socket.ts";
import { cliImageId } from "../../shared/cli-images.ts";

type App = Awaited<ReturnType<typeof createPersonalApp>>;

/** One endpoint, separate Core databases. The original database stays in place. */
export async function createWorkspaceService(options: AppOptions) {
  if (options.identity === false) throw new Error("账号工作区必须启用 NexorAI 登录");
  const dictationGlobalLimit: DictationConcurrencyLimit = { active: 0, max: 8 };
  const phoneLoginEnabled = options.phoneLoginEnabled ?? (process.env.NEXBOT_ENABLE_PHONE_LOGIN === "1");
  const primary = await createPersonalApp({ ...options, phoneLoginEnabled, hostDevice: false, accountWorkspaces: true, isAdmin: true, dictationGlobalLimit });
  const workspaces = new Map<string, App>(), pending = new Map<string, Promise<App>>();
  const deleting = new Set<string>(), quarantined = new Set<string>(), retiredKeys = new Set<string>(), retiring = new Set<Promise<void>>();
  const directory = path.join(options.dir, "account-workspaces");
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  // Deleted accounts: `<key>.json` is the deletion intent, `<key>/` the moved workspace awaiting removal.
  const trash = path.join(options.dir, "deleted-workspaces");
  mkdirSync(trash, { recursive: true, mode: 0o700 });
  const publicCoreId = String(primary.store.get("SELECT core_id FROM workspaces")!.core_id);
  const issuer = String(primary.identity!.configuration()!.base_url);
  const workspaceKey = (subject: string) => hash(JSON.stringify([issuer, subject]));
  function verifyWorkspaceSubject(key: string, candidateIssuer: string | undefined, candidateSubject: string | undefined): candidateSubject is string {
    return Boolean(candidateIssuer && candidateSubject && candidateIssuer === issuer && workspaceKey(candidateSubject) === key);
  }
  // Permanent tombstone table decoupled from deleted-workspaces/ cleanup so a retired subject
  // (including stale pre-deletion OAuth transactions) can never reopen a workspace or mint a session.
  primary.store.db.exec("CREATE TABLE IF NOT EXISTS deleted_subjects(issuer TEXT NOT NULL, subject TEXT NOT NULL, deleted_at INTEGER NOT NULL, PRIMARY KEY(issuer, subject)) STRICT;");
  const deletedKeySet = new Set<string>(
    primary.store.all("SELECT subject FROM deleted_subjects WHERE issuer=?", issuer).map((row) => workspaceKey(String(row.subject))),
  );
  function isDeletedSubject(subject: string | undefined): boolean {
    if (!subject) return false;
    return Boolean(primary.store.get("SELECT 1 FROM deleted_subjects WHERE issuer=? AND subject=?", issuer, subject));
  }
  function markDeletedSubject(key: string, subject: string | undefined): boolean {
    if (!verifyWorkspaceSubject(key, issuer, subject)) {
      console.error("Refusing to tombstone unverified workspace subject", key, subject);
      return false;
    }
    primary.store.run("INSERT OR IGNORE INTO deleted_subjects(issuer, subject, deleted_at) VALUES(?, ?, ?)", issuer, subject, Date.now());
    deletedKeySet.add(key);
    primary.identity?.invalidatePendingForSubject(subject);
    return true;
  }
  primary.identity!.isSubjectDeleted = (subject: string) => isDeletedSubject(subject);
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
  type DeletionState = "prepared" | "unknown" | "confirmed";
  type Intent = { key: string; state: DeletionState; subject?: string; at: number; objects?: string[]; inspectFailed?: boolean; feishuCleaned?: boolean };
  type ParsedIntent = { kind: "missing" } | { kind: "corrupt"; reason: string } | { kind: "valid"; intent: Intent };
  const OBJECT_TABLES = ["attachment_objects", "cli_agent_images", "bot_lifecycle_objects", "pending_attachment_deletions", "pending_attachment_uploads"] as const;
  const isMissingTableError = (error: unknown) => error instanceof Error && /no such table/i.test(error.message);
  const intentFile = (key: string) => path.join(trash, key + ".json");
  /** Atomic write via temp file + rename so crashes never produce truncated JSON intent files. */
  function writeIntent(intent: Intent) {
    const target = intentFile(intent.key);
    const temp = `${target}.tmp.${randomBytes(6).toString("hex")}`;
    writeFileSync(temp, JSON.stringify(intent), { mode: 0o600 });
    try {
      renameSync(temp, target);
    } catch (error) {
      rmSync(temp, { force: true });
      throw error;
    }
  }
  function parseIntent(key: string): ParsedIntent {
    const file = intentFile(key);
    if (!existsSync(file)) return { kind: "missing" };
    try {
      const raw = JSON.parse(readFileSync(file, "utf8")) as Partial<Intent> | null;
      if (!raw || typeof raw !== "object" || raw.key !== key) return { kind: "corrupt", reason: "invalid_key" };
      if (raw.state !== "prepared" && raw.state !== "unknown" && raw.state !== "confirmed") return { kind: "corrupt", reason: "invalid_state" };
      if (raw.objects !== undefined && (!Array.isArray(raw.objects) || !raw.objects.every((v) => typeof v === "string"))) {
        return { kind: "corrupt", reason: "invalid_objects" };
      }
      if (raw.subject !== undefined && (typeof raw.subject !== "string" || !verifyWorkspaceSubject(key, issuer, raw.subject))) {
        return { kind: "corrupt", reason: "invalid_subject" };
      }
      return {
        kind: "valid",
        intent: {
          key,
          state: raw.state,
          ...(raw.subject ? { subject: raw.subject } : {}),
          at: typeof raw.at === "number" && Number.isFinite(raw.at) ? raw.at : Date.now(),
          ...(raw.objects ? { objects: raw.objects } : {}),
          ...(raw.inspectFailed === true ? { inspectFailed: true } : {}),
          ...(raw.feishuCleaned === true ? { feishuCleaned: true } : {}),
        },
      };
    } catch {
      return { kind: "corrupt", reason: "invalid_json" };
    }
  }
  function mergeObjects(...lists: Array<readonly string[] | undefined>): string[] {
    const merged = new Set<string>();
    for (const list of lists) {
      if (!list) continue;
      for (const item of list) if (typeof item === "string" && item) merged.add(item);
    }
    return [...merged];
  }
  function collectObjectsFromStore(store: App["store"]): { keys: string[]; failed: boolean } {
    const keys: string[] = [];
    let failed = false;
    for (const table of OBJECT_TABLES) {
      try {
        for (const row of store.all(`SELECT object_key FROM ${table} WHERE object_key IS NOT NULL AND object_key<>''`)) {
          keys.push(String(row.object_key));
        }
      } catch (error) {
        if (!isMissingTableError(error)) failed = true;
      }
    }
    return { keys: mergeObjects(keys), failed };
  }
  function collectObjectsFromClosedDb(workspaceDir: string): { keys: string[]; failed: boolean } {
    if (!existsSync(workspaceDir)) return { keys: [], failed: false };
    const dbPath = path.join(workspaceDir, "core.db");
    // A workspace directory without core.db cannot be assumed to have zero OSS objects; require explicit inspection.
    if (!existsSync(dbPath)) return { keys: [], failed: true };
    const keys: string[] = [];
    let failed = false;
    let db: DatabaseSync | undefined;
    try {
      db = new DatabaseSync(dbPath, { readOnly: true });
      for (const table of OBJECT_TABLES) {
        try {
          const rows = db.prepare(`SELECT object_key FROM ${table} WHERE object_key IS NOT NULL AND object_key<>''`).all() as Array<{ object_key?: unknown }>;
          for (const row of rows) if (typeof row.object_key === "string" && row.object_key) keys.push(row.object_key);
        } catch (error) {
          if (!isMissingTableError(error)) failed = true;
        }
      }
    } catch {
      failed = true;
    } finally {
      try { db?.close(); } catch { /* ignore */ }
    }
    return { keys: mergeObjects(keys), failed };
  }
  function findClosedWorkspaceDirs(key: string): { dirs: string[]; failed: boolean; reason?: string } {
    const dirs: string[] = [];
    const liveDir = path.join(directory, key);
    try {
      lstatSync(liveDir);
      dirs.push(liveDir);
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") {
        return { dirs, failed: true, reason: `lstat_live_${(error as NodeJS.ErrnoException)?.code ?? "error"}` };
      }
    }
    let trashEntries: string[];
    try {
      trashEntries = readdirSync(trash);
    } catch (error) {
      return { dirs, failed: true, reason: `readdir_trash_${(error as NodeJS.ErrnoException)?.code ?? "error"}` };
    }
    for (const entry of trashEntries) {
      if (entry === key || (entry.startsWith(key + ".") && entry !== key + ".json" && !entry.startsWith(key + ".json.tmp."))) {
        const full = path.join(trash, entry);
        try {
          lstatSync(full);
          dirs.push(full);
        } catch (error) {
          if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") {
            return { dirs, failed: true, reason: `lstat_trash_${(error as NodeJS.ErrnoException)?.code ?? "error"}` };
          }
        }
      }
    }
    return { dirs, failed: false };
  }
  function readSubjectFromClosedDb(key: string, workspaceDir: string): { subject?: string; failed: boolean; reason?: string } {
    const dbPath = path.join(workspaceDir, "core.db");
    if (!existsSync(dbPath)) return { failed: true, reason: "missing_core_db" };
    let db: DatabaseSync | undefined;
    try {
      db = new DatabaseSync(dbPath, { readOnly: true });
      const providerRow = db.prepare("SELECT base_url FROM identity_provider WHERE id=1").get() as { base_url?: unknown } | undefined;
      if (!providerRow || typeof providerRow.base_url !== "string" || providerRow.base_url !== issuer) {
        return { failed: true, reason: "provider_issuer_mismatch" };
      }
      const rows = db.prepare("SELECT DISTINCT issuer, subject FROM external_identities").all() as Array<{ issuer?: unknown; subject?: unknown }>;
      if (rows.length === 0) return { failed: true, reason: "empty_external_identities" };
      const pairs = new Set<string>();
      let matchedSubject: string | undefined;
      for (const row of rows) {
        const rowIssuer = typeof row.issuer === "string" ? row.issuer : "";
        const rowSubject = typeof row.subject === "string" ? row.subject : "";
        if (!rowIssuer || !rowSubject) return { failed: true, reason: "malformed_identity_row" };
        pairs.add(`${rowIssuer}\0${rowSubject}`);
        if (!verifyWorkspaceSubject(key, rowIssuer, rowSubject)) {
          return { failed: true, reason: "subject_key_or_issuer_mismatch" };
        }
        matchedSubject = rowSubject;
      }
      if (pairs.size !== 1 || !matchedSubject) return { failed: true, reason: "ambiguous_identities" };
      return { subject: matchedSubject, failed: false };
    } catch (error) {
      return { failed: true, reason: isMissingTableError(error) ? "missing_identity_table" : "db_read_error" };
    } finally {
      try { db?.close(); } catch { /* ignore */ }
    }
  }
  function resolveVerifiedSubjectFromStore(key: string, store: App["store"], expectedSubject?: string): { subject?: string; failed: boolean; reason?: string } {
    const providerRow = store.get("SELECT base_url FROM identity_provider WHERE id=1") as { base_url?: unknown } | undefined;
    if (!providerRow || typeof providerRow.base_url !== "string" || providerRow.base_url !== issuer) {
      return { failed: true, reason: "provider_issuer_mismatch" };
    }
    const rows = store.all("SELECT DISTINCT issuer, subject FROM external_identities");
    if (rows.length === 0) return { failed: true, reason: "empty_external_identities" };
    const pairs = new Set<string>();
    let matchedSubject: string | undefined;
    for (const row of rows) {
      const rowIssuer = typeof row.issuer === "string" ? row.issuer : "";
      const rowSubject = typeof row.subject === "string" ? row.subject : "";
      if (!rowIssuer || !rowSubject) return { failed: true, reason: "malformed_identity_row" };
      pairs.add(`${rowIssuer}\0${rowSubject}`);
      if (!verifyWorkspaceSubject(key, rowIssuer, rowSubject)) {
        return { failed: true, reason: "subject_key_or_issuer_mismatch" };
      }
      matchedSubject = rowSubject;
    }
    if (pairs.size !== 1 || !matchedSubject) return { failed: true, reason: "ambiguous_identities" };
    if (expectedSubject !== undefined && expectedSubject !== matchedSubject) return { failed: true, reason: "store_intent_subject_mismatch" };
    return { subject: matchedSubject, failed: false };
  }
  function resolveVerifiedSubjectFromClosedDirs(key: string, candidateSubject: string | undefined): { subject?: string; verifiedPaths: Set<string>; failed: boolean; reason?: string } {
    const verifiedPaths = new Set<string>();
    if (candidateSubject !== undefined && !verifyWorkspaceSubject(key, issuer, candidateSubject)) {
      return { verifiedPaths, failed: true, reason: "intent_subject_mismatch" };
    }
    const enumerated = findClosedWorkspaceDirs(key);
    if (enumerated.failed) {
      return { verifiedPaths, failed: true, reason: enumerated.reason ?? "dir_enumeration_failed" };
    }
    const { dirs } = enumerated;
    if (dirs.length === 0) {
      // Only when every live and trash workspace directory is confirmed absent (ENOENT) may a verified intent subject finish tail cleanup.
      if (candidateSubject !== undefined) return { subject: candidateSubject, verifiedPaths, failed: false };
      return { verifiedPaths, failed: true, reason: "no_workspace_dir" };
    }
    // Whenever any workspace directory exists on disk, EVERY existing directory must independently yield a unique
    // (issuer, subject) matching both `key` and any `candidateSubject` stored in the intent.
    let verifiedSubject: string | undefined;
    for (const dir of dirs) {
      const lookup = readSubjectFromClosedDb(key, dir);
      if (lookup.failed || !lookup.subject) {
        return { verifiedPaths, failed: true, reason: lookup.reason ?? "unverified_workspace_dir" };
      }
      if (candidateSubject !== undefined && lookup.subject !== candidateSubject) {
        return { verifiedPaths, failed: true, reason: "db_intent_subject_mismatch" };
      }
      if (verifiedSubject !== undefined && verifiedSubject !== lookup.subject) {
        return { verifiedPaths, failed: true, reason: "ambiguous_dirs" };
      }
      verifiedSubject = lookup.subject;
      verifiedPaths.add(dir);
    }
    if (!verifiedSubject || !verifyWorkspaceSubject(key, issuer, verifiedSubject)) {
      return { verifiedPaths, failed: true, reason: "subject_key_mismatch" };
    }
    return { subject: verifiedSubject, verifiedPaths, failed: false };
  }
  function detachWorkspace(key: string, app: App) {
    workspaces.delete(key);
    for (const [digest, target] of sessionRoutes) if (target === app) sessionRoutes.delete(digest);
  }
  function moveToTrash(key: string) {
    const source = path.join(directory, key);
    if (!existsSync(source)) return;
    let destination = path.join(trash, key);
    if (existsSync(destination)) destination = path.join(trash, `${key}.${Date.now()}.${randomBytes(4).toString("hex")}`);
    renameSync(source, destination);
  }
  function guardWorkspaceDeletionState(key: string) {
    if (deletedKeySet.has(key)) throw new IdentityError(410, "该账号已注销，请重新注册");
    if (retiredKeys.has(key)) throw new IdentityError(410, "该账号正在注销，请稍后重试");
    if (quarantined.has(key)) throw new IdentityError(409, "该账号注销状态待确认，请联系服务管理员核查");
    if (deleting.has(key)) throw new IdentityError(410, "该账号正在注销，请稍后重试");
    const parsed = parseIntent(key);
    if (parsed.kind === "corrupt") {
      quarantined.add(key);
      console.error("Quarantining workspace due to corrupt deletion intent", key, parsed.reason);
      throw new IdentityError(409, "该账号注销状态异常，请联系服务管理员核查");
    }
    if (parsed.kind === "valid") {
      if (parsed.intent.state === "unknown" || parsed.intent.state === "prepared") {
        quarantined.add(key);
        throw new IdentityError(409, "该账号注销状态待确认，请联系服务管理员核查");
      }
      if (parsed.intent.state === "confirmed") {
        throw new IdentityError(410, "该账号正在注销，请稍后重试");
      }
    }
  }
  async function load(key: string) {
    if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
    guardWorkspaceDeletionState(key);
    const existing = workspaces.get(key); if (existing) return existing;
    const inFlight = pending.get(key); if (inFlight) return inFlight;
    if (options.maxWorkspaces && workspaces.size + pending.size >= options.maxWorkspaces) throw new IdentityError(503, "工作区容量已满，请联系服务管理员");
    const promise = (async () => {
      const dir = path.join(directory, key);
      // Subject-derived directory names are server-owned; never accept a path from HTTP.
      const keyMaterial = createHmac("sha256", options.key).update("nexbot-workspace-v1:" + key).digest();
      // Every workspace has its own authenticated stream handler and borrows the Core's recognizer.
      const app = await createPersonalApp({ ...options, phoneLoginEnabled, dictationProvider: primary.dictation.provider ?? null, dictationGlobalLimit, dir, key: keyMaterial, token: randomBytes(32).toString("base64url"),
        listen: false, serviceOrigin: primary.origin, publicCoreId, hostDevice: false, accountWorkspaces: true, isAdmin: false });
      const subject = existingSubject(app);
      if (subject && workspaceKey(String(subject)) !== key) { await app.close(); throw new Error("工作区身份索引不一致"); }
      try {
        guardWorkspaceDeletionState(key);
      } catch (error) {
        await app.close().catch(() => {});
        throw error;
      }
      // Only additional accounts can be deleted from a client; the owner's workspace has no hook and refuses.
      app.identity!.isSubjectDeleted = (s: string) => isDeletedSubject(s);
      app.identity!.prepareAccountDelete = (deletingSubject) => {
        if (retiredKeys.has(key)) throw new IdentityError(410, "该账号正在注销，请稍后重试");
        if (quarantined.has(key)) throw new IdentityError(409, "该账号注销状态待确认，暂不可操作");
        if (deleting.has(key)) throw new IdentityError(409, "该账号正在注销，请勿重复操作");
        const storeCheck = resolveVerifiedSubjectFromStore(key, app.store, deletingSubject);
        if (storeCheck.failed || !storeCheck.subject) {
          throw new IdentityError(409, "工作区身份校验不一致，已阻止注销操作");
        }
        deleting.add(key);
        try {
          const prev = parseIntent(key);
          const prevIntent = prev.kind === "valid" ? prev.intent : undefined;
          const harvested = collectObjectsFromStore(app.store);
          const objects = mergeObjects(prevIntent?.objects, harvested.keys);
          // Persist state: "unknown" BEFORE contacting nex_user: if we crash after sending the request
          // (or even after upstream 202 before writing confirmed), restart quarantines rather than resurrecting
          // or deleting unconfirmed data. If this write fails, we abort and never send the upstream request.
          writeIntent({
            key,
            state: "unknown",
            subject: deletingSubject || prevIntent?.subject,
            at: Date.now(),
            objects,
            ...(harvested.failed ? { inspectFailed: true } : {}),
          });
        } catch (error) {
          deleting.delete(key);
          throw error;
        }
      };
      app.identity!.cancelAccountDelete = () => {
        try {
          const parsed = parseIntent(key);
          if (parsed.kind === "valid" && (parsed.intent.state === "unknown" || parsed.intent.state === "prepared")) {
            rmSync(intentFile(key), { force: true });
          }
        } finally {
          deleting.delete(key);
        }
      };
      app.identity!.markAccountDeleteUnknown = (deletingSubject) => {
        quarantined.add(key);
        detachWorkspace(key, app);
        deleting.delete(key);
        try {
          const prev = parseIntent(key);
          const prevIntent = prev.kind === "valid" ? prev.intent : undefined;
          const harvested = collectObjectsFromStore(app.store);
          const objects = mergeObjects(prevIntent?.objects, harvested.keys);
          writeIntent({
            key,
            state: "unknown",
            subject: deletingSubject || prevIntent?.subject,
            at: prevIntent?.at ?? Date.now(),
            objects,
            ...(harvested.failed ? { inspectFailed: true } : {}),
          });
        } catch (error) {
          console.error("Failed to persist unknown deletion state for workspace", key, error instanceof Error ? error.message : String(error));
        }
        console.error("Quarantining workspace after uncertain upstream account deletion result; directory preserved for reconciliation", key);
        const task = (async () => {
          await new Promise<void>((resolve) => setImmediate(resolve));
          await app.close().catch(() => {});
        })().finally(() => { retiring.delete(task); });
        retiring.add(task);
      };
      app.identity!.confirmAccountDelete = (deletingSubject) => {
        // Freeze, verify subject, record permanent tombstone, invalidate pending OAuth transactions, and detach immediately upon upstream 202.
        retiredKeys.add(key);
        detachWorkspace(key, app);
        try {
          const prev = parseIntent(key);
          const prevIntent = prev.kind === "valid" ? prev.intent : undefined;
          const resolved = resolveVerifiedSubjectFromStore(key, app.store, deletingSubject || prevIntent?.subject);
          if (resolved.failed || !resolved.subject || (prevIntent?.subject && prevIntent.subject !== resolved.subject)) {
            quarantined.add(key);
            console.error("Subject verification failed after upstream 202; quarantining workspace without tombstoning", key, deletingSubject, resolved.reason);
            writeIntent({ key, state: "confirmed", at: prevIntent?.at ?? Date.now(), ...(prevIntent?.objects ? { objects: prevIntent.objects } : {}), inspectFailed: true });
            return;
          }
          const verifiedSubject = resolved.subject;
          markDeletedSubject(key, verifiedSubject);
          const harvested = collectObjectsFromStore(app.store);
          const objects = mergeObjects(prevIntent?.objects, harvested.keys);
          writeIntent({
            key,
            state: "confirmed",
            subject: verifiedSubject,
            at: prevIntent?.at ?? Date.now(),
            objects,
            ...(harvested.failed ? { inspectFailed: true } : {}),
            ...(prevIntent?.feishuCleaned === true ? { feishuCleaned: true } : {}),
          });
        } catch (error) {
          quarantined.add(key);
          console.error("Failed to write confirmed deletion intent after upstream 202; workspace remains frozen and quarantined", key, error instanceof Error ? error.message : String(error));
        }
      };
      app.identity!.onAccountDeleted = () => retire(key, app);
      workspaces.set(key, app); installChannels(app);
      if (channelsReady) { app.feishu.start(); app.wecom.start(); }
      return app;
    })();
    pending.set(key, promise);
    try { return await promise; } finally { pending.delete(key); }
  }
  /** Turns off this account's bindings, group claims, codes, memberships and queued Feishu payloads. */
  function forgetFeishu(key: string, subject: string | undefined): boolean {
    if (!verifyWorkspaceSubject(key, issuer, subject)) {
      console.error("Refusing to purge central Feishu records for unverified subject", key, subject);
      return false;
    }
    try {
      feishuRouter.purgeSubject(issuer, subject);
      return true;
    } catch (error) {
      console.error("Failed to purge central Feishu records for deleted account; keeping intent for retry", subject, error instanceof Error ? error.message : String(error));
      return false;
    }
  }
  /**
   * After the user center explicitly confirmed deletion (202):
   * record the confirmed intent first so a restart finishes the job, then revoke what only the
   * open workspace can (connector grants, Feishu bindings), close it, re-harvest any
   * newly flushed objects, move its directory aside and remove the data in the background.
   */
  function retire(key: string, app: App) {
    retiredKeys.add(key);
    deleting.add(key);
    detachWorkspace(key, app);
    let subject: string | undefined;
    let intent: Intent = { key, state: "confirmed", at: Date.now() };
    let persistedConfirmed = false;
    let subjectVerified = false;
    try {
      const prev = parseIntent(key);
      const prevIntent = prev.kind === "valid" ? prev.intent : undefined;
      const resolved = resolveVerifiedSubjectFromStore(key, app.store, prevIntent?.subject);
      const initialHarvest = collectObjectsFromStore(app.store);
      if (resolved.failed || !resolved.subject) {
        quarantined.add(key);
        console.error("Refusing irreversible retirement due to subject verification failure; quarantining workspace", key, resolved.reason);
        intent = {
          key,
          state: "confirmed",
          at: prevIntent?.at ?? Date.now(),
          objects: mergeObjects(prevIntent?.objects, initialHarvest.keys),
          inspectFailed: true,
        };
        writeIntent(intent);
        persistedConfirmed = true;
      } else {
        subject = resolved.subject;
        subjectVerified = true;
        markDeletedSubject(key, subject);
        const feishuCleaned = prevIntent?.feishuCleaned === true || forgetFeishu(key, subject);
        intent = {
          key,
          state: "confirmed",
          subject,
          at: prevIntent?.at ?? Date.now(),
          objects: mergeObjects(prevIntent?.objects, initialHarvest.keys),
          ...(initialHarvest.failed ? { inspectFailed: true } : {}),
          ...(feishuCleaned ? { feishuCleaned: true } : {}),
        };
        writeIntent(intent);
        persistedConfirmed = true;
      }
    } catch (error) {
      quarantined.add(key);
      console.error("Failed to prepare confirmed retirement intent; keeping workspace frozen and closing safely", key, error instanceof Error ? error.message : String(error));
    }
    // Let the deletion reply leave the workspace before it closes, while tracking retirement for clean shutdown.
    const task = (async () => {
      try {
        await new Promise<void>((resolve) => setImmediate(resolve));
        try {
          const liveHarvest = collectObjectsFromStore(app.store);
          intent.objects = mergeObjects(intent.objects, liveHarvest.keys);
          if (liveHarvest.failed) intent.inspectFailed = true;
          if (subjectVerified && !intent.feishuCleaned && intent.subject && forgetFeishu(key, intent.subject)) intent.feishuCleaned = true;
          writeIntent(intent);
          persistedConfirmed = true;
        } catch { /* keep previously collected objects */ }
        try {
          for (const row of app.store.all("SELECT * FROM personal_connectors WHERE provider IN ('gmail','github') AND credential IS NOT NULL")) {
            await app.connectors.oauth.disconnect(row).catch(() => {});
          }
        } catch { /* grants expire upstream */ }
        let closeFailed = false;
        try {
          await app.close();
        } catch (error) {
          closeFailed = true;
          console.warn("Workspace close failed during account deletion; preserving directory for retry", key, error instanceof Error ? error.message : String(error));
        }
        if (closeFailed || !persistedConfirmed || !subjectVerified || !verifyWorkspaceSubject(key, issuer, intent.subject)) {
          quarantined.add(key);
          intent.inspectFailed = true;
          try { writeIntent(intent); } catch { /* best effort */ }
          return;
        }
        const closedHarvest = collectObjectsFromClosedDb(path.join(directory, key));
        intent.objects = mergeObjects(intent.objects, closedHarvest.keys);
        if (closedHarvest.failed) {
          quarantined.add(key);
          intent.inspectFailed = true;
          console.warn("Failed to inspect closed workspace database during account deletion; preserving directory for retry", key);
          try { writeIntent(intent); } catch { /* best effort */ }
          return;
        }
        if (!intent.feishuCleaned && forgetFeishu(key, intent.subject)) intent.feishuCleaned = true;
        delete intent.inspectFailed;
        writeIntent(intent);
        try { moveToTrash(key); } catch { /* startup recovery will finish moving it */ }
      } catch (error) {
        console.warn("Account deletion retirement encountered an error", key, error instanceof Error ? error.message : String(error));
      } finally {
        deleting.delete(key);
      }
      await sweep();
    })().finally(() => {
      retiring.delete(task);
    });
    retiring.add(task);
  }
  let sweeping: Promise<void> | undefined;
  let sweepAgain = false;
  /** Removes moved workspaces and their stored objects ONLY for `confirmed` intents; anything that fails stays for the next sweep. */
  function sweep() {
    if (sweeping) { sweepAgain = true; return sweeping; }
    sweeping = (async () => {
      do {
        sweepAgain = false;
        for (const name of readdirSync(trash)) {
          if (!/^[a-f0-9]{64}\.json$/.test(name)) continue;
          const key = name.slice(0, 64);
          if (workspaces.has(key) || pending.has(key) || deleting.has(key) || quarantined.has(key) || existsSync(path.join(directory, key))) continue;
          const parsed = parseIntent(key);
          if (parsed.kind !== "valid") {
            if (parsed.kind === "corrupt") {
              quarantined.add(key);
              console.error("Skipping sweep for corrupt deletion intent", key, parsed.reason);
            }
            continue;
          }
          const intent = parsed.intent;
          if (intent.state !== "confirmed" || intent.inspectFailed) continue;
          const resolved = resolveVerifiedSubjectFromClosedDirs(key, intent.subject);
          if (resolved.failed || !resolved.subject) {
            quarantined.add(key);
            writeIntent({ ...intent, inspectFailed: true });
            console.error("Unable to verify subject for confirmed deletion intent before purge/removal; preserving for inspection", key, resolved.reason);
            continue;
          }
          const verifiedSubject = resolved.subject;
          markDeletedSubject(key, verifiedSubject);
          if (intent.feishuCleaned !== true) {
            if (!forgetFeishu(key, verifiedSubject)) {
              if (!intent.subject) writeIntent({ ...intent, subject: verifiedSubject });
              continue;
            }
            intent.subject = verifiedSubject;
            intent.feishuCleaned = true;
            writeIntent(intent);
          } else if (!intent.subject) {
            intent.subject = verifiedSubject;
            writeIntent(intent);
          }
          const pendingObjects = intent.objects ?? [];
          if (pendingObjects.length > 0 && !options.attachmentObjects?.delete) {
            console.warn("Skipping workspace trash removal because attachmentObjects.delete is not configured", key, pendingObjects.length);
            continue;
          }
          const remaining: string[] = [];
          for (const object of pendingObjects) {
            try { await options.attachmentObjects!.delete!(object); }
            catch { remaining.push(object); }
          }
          if (remaining.length) { writeIntent({ ...intent, objects: remaining }); continue; }
          const currentDirs = findClosedWorkspaceDirs(key);
          if (currentDirs.failed || currentDirs.dirs.some((dir) => !resolved.verifiedPaths.has(dir))) {
            quarantined.add(key);
            writeIntent({ ...intent, inspectFailed: true });
            console.error(
              "Aborting workspace trash removal due to unverified or inaccessible directory",
              key,
              currentDirs.failed ? currentDirs.reason : "unverified_directory_appeared",
            );
            continue;
          }
          for (const dir of currentDirs.dirs) {
            rmSync(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
          }
          rmSync(intentFile(key), { force: true });
          retiredKeys.delete(key);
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
    // Clean up any partial temp files from an interrupted atomic write.
    for (const name of readdirSync(trash)) {
      if (/^[a-f0-9]{64}\.json\.tmp\.[a-f0-9]+$/.test(name)) {
        rmSync(path.join(trash, name), { force: true });
      }
    }
    // Restart recovery strictly follows intent state:
    // - unknown / prepared (legacy) / corrupt: quarantine workspace (refuse loading & channels) and NEVER move or delete data.
    // - confirmed: finish harvesting objects and move aside for sweep.
    for (const name of readdirSync(trash)) {
      if (!/^[a-f0-9]{64}\.json$/.test(name)) continue;
      const key = name.slice(0, 64);
      const parsed = parseIntent(key);
      if (parsed.kind === "corrupt") {
        quarantined.add(key);
        console.error("Quarantining workspace due to corrupt deletion intent on startup", key, parsed.reason);
        continue;
      }
      if (parsed.kind !== "valid") continue;
      const existingIntent = parsed.intent;
      if (existingIntent.state === "unknown" || existingIntent.state === "prepared") {
        quarantined.add(key);
        console.error("Quarantining workspace with unconfirmed upstream deletion state on startup; awaiting reconciliation", key, existingIntent.state);
        continue;
      }
      // state === "confirmed"
      const liveDir = path.join(directory, key);
      if (existingIntent.inspectFailed && !existsSync(liveDir)) {
        quarantined.add(key);
        continue;
      }
      const resolved = resolveVerifiedSubjectFromClosedDirs(key, existingIntent.subject);
      if (resolved.failed || !resolved.subject) {
        quarantined.add(key);
        writeIntent({ ...existingIntent, inspectFailed: true });
        console.error("Unable to verify subject for confirmed deletion intent on startup; preserving directory", key, resolved.reason);
        continue;
      }
      const subject = resolved.subject;
      markDeletedSubject(key, subject);
      const feishuCleaned = existingIntent.feishuCleaned === true || forgetFeishu(key, subject);
      if (existsSync(liveDir)) {
        const harvested = collectObjectsFromClosedDb(liveDir);
        const objects = mergeObjects(existingIntent.objects, harvested.keys);
        if (harvested.failed) {
          quarantined.add(key);
          writeIntent({ ...existingIntent, subject, objects, ...(feishuCleaned ? { feishuCleaned: true } : {}), inspectFailed: true });
          console.error("Failed to inspect workspace database during confirmed deletion recovery; preserving directory", key);
          continue;
        }
        writeIntent({ key, state: "confirmed", subject, at: existingIntent.at, objects, ...(feishuCleaned ? { feishuCleaned: true } : {}) });
        moveToTrash(key);
      } else if (subject !== existingIntent.subject || feishuCleaned !== (existingIntent.feishuCleaned === true)) {
        writeIntent({ ...existingIntent, subject, ...(feishuCleaned ? { feishuCleaned: true } : {}) });
      }
    }
    void sweep();
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (!/^[a-f0-9]{64}$/.test(entry.name) || !entry.isDirectory() || lstatSync(path.join(directory, entry.name)).isSymbolicLink()) throw new Error("工作区目录无效");
      if (quarantined.has(entry.name) || deletedKeySet.has(entry.name)) continue;
      const intent = parseIntent(entry.name);
      if (intent.kind !== "missing") {
        if (intent.kind === "valid" && intent.intent.state === "confirmed" && !intent.intent.inspectFailed && verifyWorkspaceSubject(entry.name, issuer, intent.intent.subject)) {
          moveToTrash(entry.name);
        } else {
          quarantined.add(entry.name);
        }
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
      if (isDeletedSubject(grant.subject)) throw new IdentityError(410, "该账号已注销，请重新注册");
      const target = existingSubject(primary) === grant.subject ? primary : await load(workspaceKey(grant.subject));
      if (closing) throw new IdentityError(503, "服务正在重启");
      const session = await target.finance.accept(grant, () => target.agents.finance().botId, target !== primary);
      target.runtime.startRecovered(); target.changed(); return session;
    };
    primary.identity!.routeVerified = async (upstream, client, loginOptions) => {
      if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
      if (isDeletedSubject(upstream.subject)) throw new IdentityError(410, "该账号已注销，请重新注册");
      const target = existingSubject(primary) === upstream.subject ? primary : await load(workspaceKey(upstream.subject));
      if (closing) throw new IdentityError(503, "服务正在重启，请稍后重试");
      const login = target.identity!.acceptVerified(upstream, client, loginOptions);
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
      if (route === "/api/devices/hold-status" && request.method === "GET") {
        const devToken = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
        const target = apps().find((app) => Boolean(app.gateway.authenticateDeviceToken(devToken)));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if (route === "/api/ext/v1/pair" && request.method === "POST") {
        const code = (await requestBody(request)).code;
        const target = apps().find((app) => app.externalBots.ownsPairingCode(code));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if (route === "/api/ext/v1/signal" && request.method === "GET") {
        const rawKey = request.headers["x-nexbot-signal-key"];
        const signalKey = typeof rawKey === "string" ? rawKey.trim() : "";
        const target = apps().find((app) => app.externalBots.ownsSignalKey(signalKey));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if (route.startsWith("/api/ext/v1/")) {
        const extToken = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
        const target = apps().find((app) => app.externalBots.ownsToken(extToken));
        if (!target || target === primary) return false;
        await target.handleRequest(request, response); return true;
      }
      if (["/api/auth/start", "/api/auth/respond", "/api/auth/poll", "/api/auth/callback", "/api/auth/email/continue", "/api/auth/register/code", "/api/auth/register", "/api/client/identity", "/api/client/downloads", "/api/client/update"].includes(route) || route.startsWith("/api/client/installer/") || !route.startsWith("/api/")) return false;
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

// The launcher supplies a private file and derived per-workspace keys. There
// is no primary directory, vault key or fallback application in this mode.
interface LegacyConfig {
  primaryWid: string; primaryKey: string; publicCoreId: string; publicOrigin: string; issuer: string;
  cutEpoch: number; keyFile: string; directory: string; socket?: string; port?: number;
  accounts: Array<{ wid: string; key: string; keyFile: string }>;
}
interface LegacyEnvelope {
  version: number; target: string; wid: string; cutEpoch: number; requestId: string; nonce: string;
  deadline: number; route: string; sessionId?: string; sessionVersion?: number;
}
type LegacyEntry = { app: App; subject: string; key: string };
type LegacyFeishu = (wid: string, action: string, data: Record<string, unknown>) => Promise<unknown>;
const uuidPattern = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;
const keyPattern = /^[0-9a-f]{64}$/;
function requireLegacy(valid: unknown): asserts valid {
  if (!valid) throw new IdentityError(403, "旧区授权无效");
}
function privateFile(file: string): Buffer {
  requireLegacy(path.isAbsolute(file));
  const stat = lstatSync(file);
  requireLegacy(stat.isFile() && stat.nlink === 1 && (process.platform === "win32" || !(stat.mode & 0o077)));
  return readFileSync(file);
}
function legacyKey(file: string) {
  const key = privateFile(file);
  requireLegacy(key.length === 32 && key.some(byte => byte !== 0));
  return key;
}
function validateLegacyAccount(config: LegacyConfig, account: LegacyConfig["accounts"][number]) {
  requireLegacy(uuidPattern.test(account.wid) && account.wid !== config.primaryWid &&
    keyPattern.test(account.key) && account.key !== config.primaryKey);
  const dir = path.join(config.directory, account.key), file = path.join(dir, "core.db");
  requireLegacy(lstatSync(dir).isDirectory() && realpathSync(dir) === dir);
  const stat = lstatSync(file);
  requireLegacy(stat.isFile() && stat.nlink === 1);
  const db = new DatabaseSync(file, { readOnly: true });
  try {
    const row = db.prepare(`SELECT e.subject, w.core_id FROM identity_provider p
      JOIN external_identities e ON e.id=p.external_identity_id JOIN workspaces w ON w.owner_user_id=e.user_id
      WHERE p.connected=1 AND e.status='active' AND p.base_url=e.issuer AND e.issuer=?`).get(config.issuer);
    requireLegacy(row && row.core_id !== config.publicCoreId && typeof row.subject === "string" &&
      hash(JSON.stringify([config.issuer, row.subject])) === account.key);
    return { dir, subject: row.subject };
  } finally { db.close(); }
}

function legacyEnvelope(request: IncomingMessage, config: LegacyConfig, key: Buffer) {
  const encoded = request.headers["x-nex-route"], mac = request.headers["x-nex-signature"];
  requireLegacy(typeof encoded === "string" && /^[\w-]{1,8192}$/.test(encoded) &&
    typeof mac === "string" && /^[\w-]{43}$/.test(mac));
  const bytes = Buffer.from(encoded, "base64url");
  requireLegacy(timingSafeEqual(createHmac("sha256", key).update(bytes).digest(), Buffer.from(mac, "base64url")));
  const env = JSON.parse(bytes.toString("utf8")) as LegacyEnvelope;
  const now = Date.now(), raw = request.url ?? "";
  requireLegacy(uuidPattern.test(env.wid) && env.wid !== config.primaryWid && env.target === "N" &&
    env.version === 1 && env.cutEpoch === config.cutEpoch && uuidPattern.test(env.requestId) &&
    Number.isSafeInteger(env.deadline) && env.deadline > now && env.deadline <= now + 12_000 &&
    env.route.startsWith(request.method + " /") && raw.startsWith("/") && !raw.startsWith("//") &&
    /^[\w-]{43}(?:~[a-z_]+~[a-f0-9]{64}(?:~[0-9]+)?)?\.[a-f0-9]{64}$/.test(env.nonce) &&
    env.nonce.endsWith("." + hash(raw)));
  const pathname = new URL(raw, config.publicOrigin).pathname;
  requireLegacy(raw.split("?")[0] === pathname && !pathname.includes("\\") && !pathname.includes("//"));
  const salt = env.nonce.split(".")[0], [, kind, digest] = salt.split("~");
  // The signature binds the exact path and query as well as the route template.
  if (pathname.startsWith("/internal/")) {
    requireLegacy(kind === "body" && request.method === "POST" && env.route === "POST " + pathname);
  } else if (kind) {
    const allowed: Record<string, boolean> = {
      github: pathname.startsWith("/hooks/github/"), google_oauth: pathname === GOOGLE_CALLBACK,
      github_oauth: pathname === GITHUB_CALLBACK, feishu_scan: pathname.startsWith("/feishu/s/"),
      cli_image: !!cliImageId(pathname), site: pathname.startsWith(SITE_PREFIX),
      device: pathname === "/dcp/v1/connect" || pathname === "/api/devices/hold-status",
      device_pair: pathname === "/api/devices/claim", ext_pair: pathname === "/api/ext/v1/pair",
      signal: pathname === "/api/ext/v1/signal", ext: pathname.startsWith("/api/ext/v1/"),
    };
    requireLegacy(allowed[kind] === true && !env.sessionId && !env.sessionVersion);
  } else {
    requireLegacy(pathname.startsWith("/api/") && !!env.sessionId && Number.isSafeInteger(env.sessionVersion)
      && !["/api/account/delete", "/api/client/login", "/api/client/identity"].includes(pathname)
      && (!pathname.startsWith("/api/auth/") || pathname === "/api/auth/status"));
  }
  return { env, pathname, kind, digest, salt };
}
function signedLegacyRequest(request: IncomingMessage, config: LegacyConfig, key: Buffer, apps: Map<string, LegacyEntry>) {
  const { env, pathname, kind, digest, salt } = legacyEnvelope(request, config, key);
  const entry = apps.get(env.wid), now = Date.now();
  requireLegacy(entry && entry.key !== config.primaryKey);
  entry.app.store.transaction(() => {
    entry.app.store.run("DELETE FROM legacy_nonces WHERE deadline<=?", now);
    requireLegacy(entry.app.store.run("INSERT OR IGNORE INTO legacy_nonces VALUES(?,?,?)", salt, env.requestId, env.deadline).changes === 1);
  });
  delete request.headers["x-nex-route"]; delete request.headers["x-nex-signature"];
  return { entry, env, pathname, kind, digest };
}
type VerifiedLegacy = ReturnType<typeof signedLegacyRequest>;
function verifyLegacySession(input: VerifiedLegacy, request: IncomingMessage, bodyToken?: string) {
  const { entry, env, kind } = input;
  if (kind) return;
  const token = bodyToken ?? request.headers.authorization?.replace(/^Bearer /, "") ??
    request.headers.cookie?.split(";").map(v => v.trim()).find(v => v.startsWith("nex="))?.slice(4) ?? "";
  const session = entry.app.identity?.locallyAllowed(token);
  // N may already have acknowledged a replacement whose G commit is being
  // resolved. Never let a stale in-flight request clear the new login.
  if (!session && env.sessionId && env.sessionVersion &&
    entry.app.store.get("SELECT 1 FROM user_sessions WHERE id=? AND version>? AND revoked_at IS NULL", env.sessionId, env.sessionVersion)) {
    throw new IdentityError(503, "登录凭据更新中，请稍后重试");
  }
  // The dispatcher can be ahead of a SQLite logout or expiry. These
  // endpoints must still return unauthenticated status or clear the cookie.
  if (!session && ["/api/auth/status", "/api/auth/logout", "/api/client/logout", "/api/auth/refresh"].includes(input.pathname)) return;
  if (!session) throw new IdentityError(401, "登录已失效，请重新登录");
  if (session.id !== env.sessionId || session.version !== env.sessionVersion) throw new IdentityError(503, "登录凭据更新中，请稍后重试");
}
function legacyJson(response: ServerResponse, status: number, data: unknown) {
  response.writeHead(status, { "content-type": "application/json", "cache-control": "no-store" });
  response.end(JSON.stringify(data));
}

async function legacyPayload(request: IncomingMessage, digest: string, env: LegacyEnvelope) {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of request) {
    size += chunk.length; requireLegacy(size <= 64_000); chunks.push(chunk);
  }
  const raw = Buffer.concat(chunks).toString("utf8");
  requireLegacy(hash(raw) === digest && Date.now() < env.deadline);
  return JSON.parse(raw) as Record<string, unknown>;
}
function legacyInventory(store: App["store"]) {
  const keys = new Set<string>();
  for (const table of ["attachment_objects", "cli_agent_images", "bot_lifecycle_objects", "pending_attachment_deletions", "pending_attachment_uploads"]) {
    for (const row of store.all(`SELECT object_key FROM ${table} WHERE object_key IS NOT NULL AND object_key<>''`)) keys.add(String(row.object_key));
  }
  return JSON.stringify([...keys].sort());
}
function legacyLoginOptions(value: unknown): VerifiedLoginOptions | undefined {
  if (value === undefined) return undefined;
  requireLegacy(value !== null && typeof value === "object" && !Array.isArray(value));
  const options: VerifiedLoginOptions = {};
  for (const [key, field] of Object.entries(value)) {
    if (key === "isNewAccount" && typeof field === "boolean") options.isNewAccount = field;
    else if (key === "suggestedNickname" && typeof field === "string") options.suggestedNickname = field;
    else requireLegacy(false);
  }
  return options;
}
async function legacyCommand(input: VerifiedLegacy, request: IncomingMessage, response: ServerResponse, feishu?: LegacyFeishu) {
  const { env, entry: { app, subject }, pathname, digest } = input;
  const data = await legacyPayload(request, digest, env);
  const { store, identity } = app;
  requireLegacy(identity);
  if (pathname === "/internal/legacy/accept") {
    const grant = data.grantId, upstream = data.upstream as UpstreamSession;
    requireLegacy(!env.sessionId && !env.sessionVersion && typeof grant === "string" && uuidPattern.test(grant));
    if ("cancel" in data) {
      requireLegacy(data.cancel === true && Object.keys(data).length === 2);
      // G owns upstream cleanup. Fence a delayed accept even if its grant
      // has not arrived yet. The receipt outlives the encrypted reply.
      const result = store.transaction(() => {
        const old = store.get("SELECT session_id,pending_hash FROM legacy_grants WHERE id=?", grant);
        if (!old) {
          store.run("INSERT INTO legacy_grants VALUES(?,?, '', '', NULL, 0)", grant, digest);
          return { status: "absent" };
        }
        if (!old.session_id) return { status: "absent" };
        const sid = String(old.session_id);
        requireLegacy(sid !== store.session);
        const session = store.get("SELECT * FROM user_sessions WHERE id=?", sid);
        if (session && session.revoked_at == null) {
          requireLegacy(session.workspace_id === store.workspace && session.user_id === store.owner &&
            session.protocol === "native-v1" && session.version === 1 && session.token_hash === old.pending_hash);
          store.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE id=?", Date.now(), sid);
          if (session.upstream_session_ref) store.run("DELETE FROM secrets WHERE id=?", session.upstream_session_ref);
          store.audit("identity.logout", "session", sid, { reason: "undelivered_grant" });
        }
        store.run("DELETE FROM legacy_refresh WHERE sid=?", sid);
        store.run("UPDATE legacy_grants SET reply=NULL,until_ms=0 WHERE id=?", grant);
        return { status: "revoked", sid: session && session.revoked_at == null ? sid : undefined };
      });
      if (result.sid) { identity.onSessionLost?.(result.sid); app.changed(); }
      return legacyJson(response, 200, { grantId: grant, status: result.status });
    }
    requireLegacy(upstream?.subject === subject && upstream.expiresAt > Date.now() && typeof data.name === "string" &&
      (!data.instanceHash || typeof data.instanceHash === "string" && keyPattern.test(data.instanceHash)));
    const name = data.name, instanceHash = data.instanceHash as string | undefined;
    const options = legacyLoginOptions(data.options);
    const login = store.transaction(() => {
      // acceptVerified joins this transaction, including the receipt and the
      // pending digest. A lost response must never issue another session.
      const old = store.get("SELECT * FROM legacy_grants WHERE id=?", grant);
      if (old) {
        requireLegacy(old.request_hash === digest && Number(old.until_ms) > Date.now() && old.reply);
        const saved = JSON.parse(store.decrypt(String(old.reply))) as { token: string };
        requireLegacy(identity.locallyAllowed(saved.token));
        return saved;
      }
      // Bootstrap only a newly allocated, still unlinked N workspace. No
      // local bootstrap credential ever leaves this SQLite transaction.
      const linking = !identity.connected();
      if (linking) {
        const at = Date.now();
        store.run("INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at) VALUES(?,?,?,?, 'local','local',?,?)",
          store.session, store.workspace, store.owner, hash(randomBytes(32).toString("base64url")), at, at + 60_000);
      }
      const issued = identity.acceptVerified(upstream, { name, instanceHash }, options);
      const result = options?.isNewAccount
        ? { ...issued, needsNickname: store.nicknameOnboardingState().pending }
        : issued;
      if (linking) store.run("UPDATE user_sessions SET revoked_at=? WHERE id=? AND protocol='local' AND revoked_at IS NULL", Date.now(), store.session);
      store.run("UPDATE legacy_grants SET reply=NULL WHERE until_ms<=?", Date.now());
      store.run("INSERT INTO legacy_grants VALUES(?,?,?,?,?,?)", grant, digest, result.sessionId, hash(result.token),
        store.encrypt(JSON.stringify(result)), Math.min(result.expiresAt, Date.now() + 600_000));
      return result;
    });
    app.runtime.startRecovered(); app.changed();
    return legacyJson(response, 200, login);
  }
  if (pathname === "/internal/legacy/feishu" && feishu) {
    return legacyJson(response, 200, await feishu(env.wid, "deliver", data));
  }
  if (pathname === "/internal/legacy/logout" &&
      (!env.sessionId || env.sessionId === store.session || !Number.isSafeInteger(env.sessionVersion))) {
    return legacyJson(response, 422, { rejected: env.requestId, reason: "invalid" });
  }
  requireLegacy(!!env.sessionId && env.sessionId !== store.session && Number.isSafeInteger(env.sessionVersion));
  const sid = env.sessionId, version = env.sessionVersion!;
  if (pathname === "/internal/legacy/logout") {
    // The G denial precedes this retryable command. A concurrent confirmation
    // can have advanced the same session to the next version.
    if (store.get("SELECT 1 FROM user_sessions WHERE id=? AND version>=? AND revoked_at IS NULL", sid, version)) {
      await identity.revoke(sid);
    }
    store.run("DELETE FROM legacy_refresh WHERE sid=?", sid);
    return legacyJson(response, 200, { ok: true });
  }
  if (pathname === "/internal/legacy/confirm") {
    const next = data.replacement, at = Date.now();
    requireLegacy(typeof next === "string" && keyPattern.test(next));
    const rotated = store.transaction(() => {
      if (store.get("SELECT 1 FROM user_sessions WHERE id=? AND version=? AND token_hash=? AND revoked_at IS NULL", sid, version + 1, next)) return false;
      const pending = store.get("SELECT * FROM legacy_refresh WHERE sid=? AND version=? AND replacement=? AND expires>?", sid, version, next, at);
      requireLegacy(pending);
      requireLegacy(store.run("UPDATE user_sessions SET token_hash=?,expires_at=?,status_checked_at=?,version=version+1 WHERE id=? AND version=? AND token_hash=? AND revoked_at IS NULL",
        next, pending.expires, at, sid, version, pending.previous).changes === 1);
      store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", at, sid);
      store.run("DELETE FROM legacy_refresh WHERE sid=?", sid);
      store.audit("identity.refresh", "session", sid, { protocol: "native-v1" });
      return true;
    });
    if (rotated) {
      identity.rememberLegacyRefresh(sid, version + 1, at);
      app.changed();
    }
    return legacyJson(response, 200, { ok: true });
  }
  requireLegacy(typeof data.token === "string");
  const refresh = pathname === "/internal/legacy/refresh";
  const session = await identity.authenticate(data.token, !refresh);
  if (!session && store.get("SELECT 1 FROM user_sessions WHERE id=? AND version>? AND revoked_at IS NULL", sid, version)) {
    throw new IdentityError(503, "登录凭据更新中，请稍后重试");
  }
  if (!session) throw new IdentityError(401, "登录已失效，请重新登录");
  if (session.id !== sid || session.version !== version) throw new IdentityError(503, "登录凭据更新中，请稍后重试");
  if (refresh) {
    const token = data.token, previous = hash(token), at = Date.now();
    const login = store.transaction(() => {
      store.run("DELETE FROM legacy_refresh WHERE expires<=?", at);
      const saved = store.get("SELECT reply FROM legacy_refresh WHERE sid=? AND version=? AND previous=?", sid, version, previous);
      if (saved) return JSON.parse(store.decrypt(String(saved.reply))) as unknown;
      requireLegacy(store.get("SELECT 1 FROM user_sessions WHERE id=? AND version=? AND token_hash=? AND revoked_at IS NULL AND expires_at>?", sid, version, previous, at));
      const secret = store.get("SELECT ciphertext FROM secrets WHERE id=?", session.upstream_session_ref);
      requireLegacy(secret);
      const u = JSON.parse(store.decrypt(String(secret.ciphertext))) as UpstreamSession;
      requireLegacy(u.subject === subject && Number.isSafeInteger(u.expiresAt) && u.expiresAt > at);
      const expiresAt = Math.min(u.expiresAt, at + 30 * 86_400_000);
      const ceiling = expiresAt <= Number(session.expires_at) && expiresAt - at <= 1_800_000;
      const result = { token: ceiling ? token : randomBytes(32).toString("base64url"), sessionId: sid, coreId: identity.clients.coreId(),
        expiresAt: ceiling ? Number(session.expires_at) : expiresAt, protocol: "native-v1", version: 1 };
      if (ceiling) store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", at, sid);
      else store.run("INSERT INTO legacy_refresh VALUES(?,?,?,?,?,?)", sid, version, previous, hash(result.token), expiresAt, store.encrypt(JSON.stringify(result)));
      return result;
    });
    return legacyJson(response, 200, login);
  }
  if (pathname === "/internal/legacy/revoke") {
    if (typeof data.client !== "string" || !store.get("SELECT 1 FROM client_sessions WHERE session_id=?", data.client)) {
      throw new IdentityError(404, "客户端会话不存在");
    }
    return legacyJson(response, 200, { ok: true });
  }
  const deletionId = data.deletionId;
  requireLegacy(pathname === "/internal/legacy/delete" && typeof deletionId === "string" && uuidPattern.test(deletionId));
  const secret = store.get("SELECT ciphertext FROM secrets WHERE id=?", session.upstream_session_ref);
  requireLegacy(secret);
  const upstream = JSON.parse(store.decrypt(String(secret.ciphertext))) as UpstreamSession;
  requireLegacy(upstream.subject === subject);
  // Read-only preflight. The service only pauses a workspace on a separate,
  // signed decision after G has contacted the user center.
  const inventoryHash = hash(legacyInventory(store));
  return legacyJson(response, 200, { deletionId, inventoryHash, upstream });
}
/** Private listener. The launcher owns the root lock and supplies an explicit
 * allowlist. Never discover workspaces by enumerating the old root. */
export async function runLegacyService(
  configFile: string,
  lock: (dir: string) => () => void,
  options: (dir: string, key: Buffer) => AppOptions,
  feishu?: LegacyFeishu,
) {
  let config: LegacyConfig;
  try { config = JSON.parse(privateFile(configFile).toString("utf8")) as LegacyConfig; }
  catch { throw new Error("旧区配置无效"); }
  const origin = new URL(config.publicOrigin);
  requireLegacy(config.issuer === NEX_USER_ORIGIN && !!config.publicCoreId && origin.protocol === "https:" &&
    origin.origin === config.publicOrigin && uuidPattern.test(config.primaryWid) && keyPattern.test(config.primaryKey) &&
    Number.isSafeInteger(config.cutEpoch) && config.cutEpoch >= 0 && Array.isArray(config.accounts) &&
    path.isAbsolute(config.directory) && realpathSync(config.directory) === config.directory);
  const root = path.dirname(configFile);
  requireLegacy(realpathSync(root) === root && root !== config.directory && !existsSync(path.join(root,"core.db")));
  requireLegacy(process.platform === "win32" ? Number.isInteger(config.port) && config.port! > 0 && config.port! <= 65535 :
    !!config.socket && path.dirname(config.socket) === root && !(lstatSync(root).mode & 0o077));
  const signingKey = legacyKey(config.keyFile);
  const ids = new Set<string>(), keys = new Set<string>();
  const accounts = config.accounts.map(account => {
    requireLegacy(!ids.has(account.wid) && !keys.has(account.key));
    ids.add(account.wid); keys.add(account.key);
    return { account, checked: validateLegacyAccount(config, account) };
  });
  const apps = new Map<string, LegacyEntry>();
  const limit: DictationConcurrencyLimit = { active: 0, max: 8 };
  const provider = configuredDictationProvider();
  const closing = new Set<Promise<void>>();
  const isolate = (wid: string) => {
    const entry = apps.get(wid);
    requireLegacy(entry);
    apps.delete(wid);
    const task = entry.app.close().finally(() => { entry.app.store.key.fill(0); closing.delete(task); });
    closing.add(task);
    return task;
  };
  const server = createServer((req, res) => {
    void (async () => {
      if (req.url === "/internal/legacy/enroll" || req.url === "/internal/legacy/quarantine") {
        const { env, digest, salt } = legacyEnvelope(req, config, signingKey);
        const body = await legacyPayload(req, digest, env);
        requireLegacy(!env.sessionId && !env.sessionVersion);
        registry.prepare("DELETE FROM nonce WHERE deadline<=?").run(Date.now());
        requireLegacy(registry.prepare("INSERT OR IGNORE INTO nonce VALUES(?,?,?)").run(salt, env.requestId, env.deadline).changes === 1);
        if (busy.has(env.wid)) throw new IdentityError(503, "旧区正在切换");
        busy.add(env.wid);
        try {
          if (req.url.endsWith("/enroll")) await enroll(env.wid, body);
          else {
            const reason = await quarantine(env.wid, body);
            if (reason) return legacyJson(res, 422, { rejected: env.requestId, reason });
          }
          return legacyJson(res, 200, { ok: true });
        } finally { busy.delete(env.wid); }
      }
      const verified = signedLegacyRequest(req, config, signingKey, apps);
      if (verified.kind === "body") {
        return legacyCommand(verified, req, res, feishu);
      }
      const sessionToken = verified.pathname === "/api/session" ? String((await requestBody(req)).token ?? "") : undefined;
      verifyLegacySession(verified, req, sessionToken);
      requireLegacy(apps.get(verified.env.wid) === verified.entry);
      verified.entry.app.server.emit("request", req, res);
    })().catch((error: unknown) => {
      if (res.headersSent) res.destroy();
      else if (error instanceof IdentityError) legacyJson(res, error.status, { error: error.message });
      else legacyJson(res, 503, { error: "旧区服务暂不可用" });
    });
  });
  server.on("upgrade", (req, socket, head) => {
    try {
      const verified = signedLegacyRequest(req, config, signingKey, apps);
      requireLegacy(verified.kind !== "body");
      try {
        verifyLegacySession(verified, req);
      } catch (error) {
        if (error instanceof IdentityError && [401, 403, 429, 503].includes(error.status)) {
          return refuseUpgrade(socket, error.status);
        }
        throw error;
      }
      verified.entry.app.handleUpgrade(req, socket, head);
    } catch { socket.destroy(); }
  });
  const busy = new Set<string>();
  // This directory is separate from every workspace and the primary root.
  // It contains only N keys approved by G and per-request replay barriers.
  const registryFile = path.join(root, "legacy-directory.db");
  if (existsSync(registryFile)) {
    const stat = lstatSync(registryFile);
    requireLegacy(stat.isFile() && stat.nlink === 1 && (process.platform === "win32" || !(stat.mode & 0o077)));
  } else writeFileSync(registryFile, "", { mode: 0o600, flag: "wx" });
  const release = lock(root);
  let registry!: DatabaseSync;
  let stop!: () => void;
  const stopped = new Promise<void>(resolve => { stop = resolve; });
  const message = (value: unknown) => { if (value === "stop") stop(); };
  process.once("SIGINT", stop); process.once("SIGTERM", stop); process.on("message", message);
  const held = (wid: string) => !!registry.prepare("SELECT 1 FROM quarantine WHERE wid=? AND held=1").get(wid);
  const open = async (account: { wid: string; key: string }, checked: { dir: string; material: Buffer; subject: string }, fresh = false) => {
      const { dir, material, subject } = checked;
      let liveKey: Buffer;
      try {
        if (apps.has(account.wid) || held(account.wid)) return;
        requireLegacy(material.length === 32 && material.some(b => b !== 0) && !timingSafeEqual(material, signingKey));
        liveKey = Buffer.from(material);
      } finally { material.fill(0); }
      const app = await createPersonalApp({
        ...options(dir, liveKey), legacyOnly: true, accountWorkspaces: true, isAdmin: false, hostDevice: false, listen: false,
        publicOrigin: origin.origin, serviceOrigin: origin.origin, publicCoreId: config.publicCoreId,
        dictationGlobalLimit: limit, dictationProvider: provider ?? null,
      }).catch(error => { liveKey.fill(0); throw error; });
      if (fresh && !app.identity?.connected()) app.store.run("UPDATE workspaces SET core_id=? WHERE id=?", account.wid, app.store.workspace);
      app.store.db.exec(`
        CREATE TABLE IF NOT EXISTS legacy_nonces(nonce TEXT PRIMARY KEY, request_id TEXT UNIQUE, deadline INTEGER NOT NULL) STRICT;
        CREATE INDEX IF NOT EXISTS legacy_nonce_expiry ON legacy_nonces(deadline);
        CREATE TABLE IF NOT EXISTS legacy_grants(id TEXT PRIMARY KEY, request_hash TEXT NOT NULL, session_id TEXT NOT NULL,
          pending_hash TEXT NOT NULL, reply TEXT, until_ms INTEGER NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS legacy_refresh(sid TEXT PRIMARY KEY, version INTEGER NOT NULL, previous TEXT NOT NULL, replacement TEXT NOT NULL, expires INTEGER NOT NULL, reply TEXT NOT NULL) STRICT;
      `);
      app.wecom.otherWorkspaces = () => [...apps.values()].filter(v => v.app !== app).map(v => v.app.wecom);
      if (app.push) app.push.otherWorkspaces = () => [...apps.values()].filter(v => v.app !== app).map(v => v.app.store);
      app.setFeishuAccounts((action, data) => {
        if (!feishu) throw new IdentityError(503, "共享通道暂不可用");
        return feishu(account.wid, action, data);
      });
      apps.set(account.wid, { app, subject, key: account.key });
      app.feishu.start(); app.wecom.start();
  };
  const loadEnrolled = async (wid: string) => {
    const row = registry.prepare("SELECT * FROM enrollment WHERE wid=?").get(wid);
    requireLegacy(row && typeof row.subject === "string" && typeof row.key === "string" && row.material instanceof Uint8Array);
    try {
      const key = hash(JSON.stringify([config.issuer, row.subject]));
      requireLegacy(key === row.key && key !== config.primaryKey && !keys.has(key) && uuidPattern.test(wid) && !ids.has(wid) && wid !== config.primaryWid);
      if (held(wid) || apps.has(wid)) return;
      const dir = path.join(config.directory, key), file = path.join(dir, "core.db");
      if (!existsSync(dir)) mkdirSync(dir, { mode: 0o700 });
      requireLegacy(lstatSync(dir).isDirectory() && realpathSync(dir) === dir);
      if (existsSync(file)) {
        const stat = lstatSync(file);
        requireLegacy(stat.isFile() && stat.nlink === 1);
        const db = new DatabaseSync(file, { readOnly: true });
        try {
          const owner = db.prepare("SELECT core_id FROM workspaces").get();
          requireLegacy(owner && owner.core_id !== config.publicCoreId);
          const identity = db.prepare("SELECT p.connected,e.subject,e.issuer FROM identity_provider p LEFT JOIN external_identities e ON e.id=p.external_identity_id").get();
          requireLegacy(identity && (!identity.connected || identity.subject === row.subject && identity.issuer === config.issuer));
        } finally { db.close(); }
      }
      const material = Buffer.from(row.material);
      await open({ wid, key }, { dir, material, subject: row.subject }, true);
    } finally {
      row.material.fill(0);
    }
  };
  const enroll = async (wid: string, body: Record<string, unknown>) => {
    const { subject, material } = body;
    requireLegacy(typeof subject === "string" && !!subject && typeof material === "string" && keyPattern.test(material));
    const key = hash(JSON.stringify([config.issuer, subject]));
    requireLegacy(!ids.has(wid) && key !== config.primaryKey && !keys.has(key) && !held(wid));
    const old = registry.prepare("SELECT * FROM enrollment WHERE wid=?").get(wid);
    const bytes = Buffer.from(material, "hex");
    try {
      requireLegacy(bytes.some(b => b !== 0) && !timingSafeEqual(bytes, signingKey));
      if (old) requireLegacy(old.key === key && old.material instanceof Uint8Array && timingSafeEqual(old.material, bytes));
      else {
        // Never adopt a pre-existing, unregistered directory, even on retry.
        requireLegacy(!existsSync(path.join(config.directory, key)));
        registry.prepare("INSERT INTO enrollment VALUES(?,?,?,?)").run(wid, key, subject, bytes);
      }
    } finally {
      bytes.fill(0);
      if (old?.material instanceof Uint8Array) old.material.fill(0);
    }
    await loadEnrolled(wid);
  };
  const quarantine = async (wid: string, body: Record<string, unknown>) => {
    const { deletionId, hold } = body;
    if (typeof deletionId !== "string" || !uuidPattern.test(deletionId) || typeof hold !== "boolean") return "invalid";
    const existing = accounts.find(a => a.account.wid === wid);
    requireLegacy(existing?.checked || registry.prepare("SELECT 1 FROM enrollment WHERE wid=?").get(wid));
    const old = registry.prepare("SELECT * FROM quarantine WHERE id=?").get(deletionId);
    if (old && old.wid !== wid) return "mismatch";
    if (hold) {
      // A retried hold cannot undo a later confirmed release.
      if (old) return;
      const entry = apps.get(wid);
      requireLegacy(entry);
      const { store } = entry.app;
      registry.prepare("INSERT INTO quarantine VALUES(?,?,1,?)").run(deletionId, wid, store.encrypt(legacyInventory(store)));
      await isolate(wid);
    } else {
      registry.prepare("INSERT INTO quarantine VALUES(?,?,0,NULL) ON CONFLICT(id) DO UPDATE SET held=0,inventory=NULL").run(deletionId, wid);
      if (existing?.checked) await open(existing.account, { ...existing.checked, material: legacyKey(existing.account.keyFile) });
      else await loadEnrolled(wid);
    }
  };
  try {
    registry = new DatabaseSync(registryFile);
    registry.exec(`
      PRAGMA synchronous=FULL;
      CREATE TABLE IF NOT EXISTS enrollment(wid TEXT PRIMARY KEY,key TEXT UNIQUE,subject TEXT NOT NULL,material BLOB NOT NULL) STRICT;
      CREATE TABLE IF NOT EXISTS nonce(salt TEXT PRIMARY KEY,request_id TEXT UNIQUE,deadline INTEGER NOT NULL) STRICT;
      CREATE TABLE IF NOT EXISTS quarantine(id TEXT PRIMARY KEY,wid TEXT NOT NULL,held INTEGER NOT NULL,inventory TEXT) STRICT;
    `);
    for (const { account, checked } of accounts) await open(account, { ...checked, material: legacyKey(account.keyFile) });
    for (const { wid } of registry.prepare("SELECT wid FROM enrollment").all()) await loadEnrolled(String(wid));
    provider?.warmup?.();
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      if (process.platform === "win32") server.listen(config.port!, "127.0.0.1", resolve);
      else server.listen(config.socket!, resolve);
    });
    if (process.platform !== "win32") chmodSync(config.socket!, 0o600);
    process.stdout.write(JSON.stringify({ type: "ready", pid: process.pid, legacyOnly: true, count: apps.size }) + "\n");
    await stopped;
  } finally {
    process.off("SIGINT", stop); process.off("SIGTERM", stop); process.off("message", message);
    server.close(); server.closeAllConnections();
    try {
      await Promise.allSettled([...closing, ...[...apps.values()].map(v => v.app.close().finally(() => v.app.store.key.fill(0)))]);
      await provider?.close?.();
    } finally { registry?.close(); signingKey.fill(0); release(); }
  }
}
