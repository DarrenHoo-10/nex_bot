import { COMPUTER_STREAM_PATH } from "../../shared/computer-preview.ts";
import { DICTATION_PATH } from "../../shared/dictation.ts";
import { createHmac, randomBytes } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { createPersonalApp } from "./index.ts";
import { SITE_PREFIX } from "./cli-agents/files.ts";
import { hash } from "./store.ts";
import { IdentityError } from "./identity-provider.ts";
import { requestBody } from "./http-body.ts";
import { FeishuWorkspaceRouter } from "./feishu/workspace-router.ts";
import { feishuScanToken } from "./feishu/module.ts";
import { GOOGLE_CALLBACK } from "./gmail-provider.ts";
import { GITHUB_CALLBACK } from "./github-provider.ts";
import { CLI_STREAM_PATH } from "./upgrade.ts";
import { cliImageId } from "../../shared/cli-images.ts";
/** One endpoint, separate Core databases. The original database stays in place. */
export async function createWorkspaceService(options) {
    if (options.identity === false)
        throw new Error("账号工作区必须启用 NexorAI 登录");
    const dictationGlobalLimit = { active: 0, max: 8 };
    const primary = await createPersonalApp({ ...options, hostDevice: false, accountWorkspaces: true, isAdmin: true, dictationGlobalLimit });
    const workspaces = new Map(), pending = new Map();
    const deleting = new Set(), quarantined = new Set(), retiredKeys = new Set(), retiring = new Set();
    const directory = path.join(options.dir, "account-workspaces");
    mkdirSync(directory, { recursive: true, mode: 0o700 });
    // Deleted accounts: `<key>.json` is the deletion intent, `<key>/` the moved workspace awaiting removal.
    const trash = path.join(options.dir, "deleted-workspaces");
    mkdirSync(trash, { recursive: true, mode: 0o700 });
    const publicCoreId = String(primary.store.get("SELECT core_id FROM workspaces").core_id);
    const issuer = String(primary.identity.configuration().base_url);
    const workspaceKey = (subject) => hash(JSON.stringify([issuer, subject]));
    function verifyWorkspaceSubject(key, candidateIssuer, candidateSubject) {
        return Boolean(candidateIssuer && candidateSubject && candidateIssuer === issuer && workspaceKey(candidateSubject) === key);
    }
    // Permanent tombstone table decoupled from deleted-workspaces/ cleanup so a retired subject
    // (including stale pre-deletion OAuth transactions) can never reopen a workspace or mint a session.
    primary.store.db.exec("CREATE TABLE IF NOT EXISTS deleted_subjects(issuer TEXT NOT NULL, subject TEXT NOT NULL, deleted_at INTEGER NOT NULL, PRIMARY KEY(issuer, subject)) STRICT;");
    const deletedKeySet = new Set(primary.store.all("SELECT subject FROM deleted_subjects WHERE issuer=?", issuer).map((row) => workspaceKey(String(row.subject))));
    function isDeletedSubject(subject) {
        if (!subject)
            return false;
        return Boolean(primary.store.get("SELECT 1 FROM deleted_subjects WHERE issuer=? AND subject=?", issuer, subject));
    }
    function markDeletedSubject(key, subject) {
        if (!verifyWorkspaceSubject(key, issuer, subject)) {
            console.error("Refusing to tombstone unverified workspace subject", key, subject);
            return false;
        }
        primary.store.run("INSERT OR IGNORE INTO deleted_subjects(issuer, subject, deleted_at) VALUES(?, ?, ?)", issuer, subject, Date.now());
        deletedKeySet.add(key);
        primary.identity?.invalidatePendingForSubject(subject);
        return true;
    }
    primary.identity.isSubjectDeleted = (subject) => isDeletedSubject(subject);
    let closing = false;
    let shutdown;
    let channelsReady = false;
    const apps = () => [primary, ...workspaces.values()];
    const sessionRoutes = new Map();
    function workspaceForSession(token) {
        if (!token || token.length > 200)
            return undefined;
        const digest = hash(token);
        const owns = (app) => app.store.get("SELECT id FROM user_sessions WHERE token_hash=?", digest);
        // Reuse the route learned while opening the chat. The selected workspace still authorizes the request.
        const cached = sessionRoutes.get(digest);
        if (cached && owns(cached))
            return cached;
        if (cached)
            sessionRoutes.delete(digest);
        const target = apps().find(app => app !== cached && owns(app));
        if (target) {
            sessionRoutes.set(digest, target);
            if (sessionRoutes.size > 512)
                sessionRoutes.delete(sessionRoutes.keys().next().value);
        }
        return target;
    }
    const feishuRouter = new FeishuWorkspaceRouter(primary.store, apps);
    feishuRouter.setSharedApp(options.sharedFeishuAppId ?? options.stock?.managedAppId ?? process.env.NEX_CORE_STOCK_FEISHU_APP_ID);
    function installChannels(app) {
        app.wecom.otherWorkspaces = () => apps().filter(other => other !== app).map(other => other.wecom);
        // A device signing into a different account after an offline logout must stop receiving the old account's alerts.
        if (app.push)
            app.push.otherWorkspaces = () => apps().filter(other => other !== app).map(other => other.store);
        feishuRouter.install(app);
        app.setFeishuAccounts((action, data) => action === 'list' ? feishuRouter.appsFor(app) : action === 'bind' ? feishuRouter.startBinding(app, data) : action === 'unbind' ? feishuRouter.unbind(app, data) : feishuRouter.claim(app, data));
    }
    installChannels(primary);
    const feishuRecovery = setInterval(() => { if (!closing)
        void feishuRouter.recover(); }, 1000);
    feishuRecovery.unref();
    function existingSubject(app) {
        return app.store.get("SELECT e.subject FROM external_identities e JOIN identity_provider p ON p.external_identity_id=e.id WHERE e.issuer=? AND e.status='active'", issuer)?.subject;
    }
    const OBJECT_TABLES = ["attachment_objects", "cli_agent_images", "bot_lifecycle_objects", "pending_attachment_deletions", "pending_attachment_uploads"];
    const isMissingTableError = (error) => error instanceof Error && /no such table/i.test(error.message);
    const intentFile = (key) => path.join(trash, key + ".json");
    /** Atomic write via temp file + rename so crashes never produce truncated JSON intent files. */
    function writeIntent(intent) {
        const target = intentFile(intent.key);
        const temp = `${target}.tmp.${randomBytes(6).toString("hex")}`;
        writeFileSync(temp, JSON.stringify(intent), { mode: 0o600 });
        try {
            renameSync(temp, target);
        }
        catch (error) {
            rmSync(temp, { force: true });
            throw error;
        }
    }
    function parseIntent(key) {
        const file = intentFile(key);
        if (!existsSync(file))
            return { kind: "missing" };
        try {
            const raw = JSON.parse(readFileSync(file, "utf8"));
            if (!raw || typeof raw !== "object" || raw.key !== key)
                return { kind: "corrupt", reason: "invalid_key" };
            if (raw.state !== "prepared" && raw.state !== "unknown" && raw.state !== "confirmed")
                return { kind: "corrupt", reason: "invalid_state" };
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
        }
        catch {
            return { kind: "corrupt", reason: "invalid_json" };
        }
    }
    function mergeObjects(...lists) {
        const merged = new Set();
        for (const list of lists) {
            if (!list)
                continue;
            for (const item of list)
                if (typeof item === "string" && item)
                    merged.add(item);
        }
        return [...merged];
    }
    function collectObjectsFromStore(store) {
        const keys = [];
        let failed = false;
        for (const table of OBJECT_TABLES) {
            try {
                for (const row of store.all(`SELECT object_key FROM ${table} WHERE object_key IS NOT NULL AND object_key<>''`)) {
                    keys.push(String(row.object_key));
                }
            }
            catch (error) {
                if (!isMissingTableError(error))
                    failed = true;
            }
        }
        return { keys: mergeObjects(keys), failed };
    }
    function collectObjectsFromClosedDb(workspaceDir) {
        if (!existsSync(workspaceDir))
            return { keys: [], failed: false };
        const dbPath = path.join(workspaceDir, "core.db");
        // A workspace directory without core.db cannot be assumed to have zero OSS objects; require explicit inspection.
        if (!existsSync(dbPath))
            return { keys: [], failed: true };
        const keys = [];
        let failed = false;
        let db;
        try {
            db = new DatabaseSync(dbPath, { readOnly: true });
            for (const table of OBJECT_TABLES) {
                try {
                    const rows = db.prepare(`SELECT object_key FROM ${table} WHERE object_key IS NOT NULL AND object_key<>''`).all();
                    for (const row of rows)
                        if (typeof row.object_key === "string" && row.object_key)
                            keys.push(row.object_key);
                }
                catch (error) {
                    if (!isMissingTableError(error))
                        failed = true;
                }
            }
        }
        catch {
            failed = true;
        }
        finally {
            try {
                db?.close();
            }
            catch { /* ignore */ }
        }
        return { keys: mergeObjects(keys), failed };
    }
    function findClosedWorkspaceDirs(key) {
        const dirs = [];
        const liveDir = path.join(directory, key);
        try {
            lstatSync(liveDir);
            dirs.push(liveDir);
        }
        catch (error) {
            if (error?.code !== "ENOENT") {
                return { dirs, failed: true, reason: `lstat_live_${error?.code ?? "error"}` };
            }
        }
        let trashEntries;
        try {
            trashEntries = readdirSync(trash);
        }
        catch (error) {
            return { dirs, failed: true, reason: `readdir_trash_${error?.code ?? "error"}` };
        }
        for (const entry of trashEntries) {
            if (entry === key || (entry.startsWith(key + ".") && entry !== key + ".json" && !entry.startsWith(key + ".json.tmp."))) {
                const full = path.join(trash, entry);
                try {
                    lstatSync(full);
                    dirs.push(full);
                }
                catch (error) {
                    if (error?.code !== "ENOENT") {
                        return { dirs, failed: true, reason: `lstat_trash_${error?.code ?? "error"}` };
                    }
                }
            }
        }
        return { dirs, failed: false };
    }
    function readSubjectFromClosedDb(key, workspaceDir) {
        const dbPath = path.join(workspaceDir, "core.db");
        if (!existsSync(dbPath))
            return { failed: true, reason: "missing_core_db" };
        let db;
        try {
            db = new DatabaseSync(dbPath, { readOnly: true });
            const providerRow = db.prepare("SELECT base_url FROM identity_provider WHERE id=1").get();
            if (!providerRow || typeof providerRow.base_url !== "string" || providerRow.base_url !== issuer) {
                return { failed: true, reason: "provider_issuer_mismatch" };
            }
            const rows = db.prepare("SELECT DISTINCT issuer, subject FROM external_identities").all();
            if (rows.length === 0)
                return { failed: true, reason: "empty_external_identities" };
            const pairs = new Set();
            let matchedSubject;
            for (const row of rows) {
                const rowIssuer = typeof row.issuer === "string" ? row.issuer : "";
                const rowSubject = typeof row.subject === "string" ? row.subject : "";
                if (!rowIssuer || !rowSubject)
                    return { failed: true, reason: "malformed_identity_row" };
                pairs.add(`${rowIssuer}\0${rowSubject}`);
                if (!verifyWorkspaceSubject(key, rowIssuer, rowSubject)) {
                    return { failed: true, reason: "subject_key_or_issuer_mismatch" };
                }
                matchedSubject = rowSubject;
            }
            if (pairs.size !== 1 || !matchedSubject)
                return { failed: true, reason: "ambiguous_identities" };
            return { subject: matchedSubject, failed: false };
        }
        catch (error) {
            return { failed: true, reason: isMissingTableError(error) ? "missing_identity_table" : "db_read_error" };
        }
        finally {
            try {
                db?.close();
            }
            catch { /* ignore */ }
        }
    }
    function resolveVerifiedSubjectFromStore(key, store, expectedSubject) {
        const providerRow = store.get("SELECT base_url FROM identity_provider WHERE id=1");
        if (!providerRow || typeof providerRow.base_url !== "string" || providerRow.base_url !== issuer) {
            return { failed: true, reason: "provider_issuer_mismatch" };
        }
        const rows = store.all("SELECT DISTINCT issuer, subject FROM external_identities");
        if (rows.length === 0)
            return { failed: true, reason: "empty_external_identities" };
        const pairs = new Set();
        let matchedSubject;
        for (const row of rows) {
            const rowIssuer = typeof row.issuer === "string" ? row.issuer : "";
            const rowSubject = typeof row.subject === "string" ? row.subject : "";
            if (!rowIssuer || !rowSubject)
                return { failed: true, reason: "malformed_identity_row" };
            pairs.add(`${rowIssuer}\0${rowSubject}`);
            if (!verifyWorkspaceSubject(key, rowIssuer, rowSubject)) {
                return { failed: true, reason: "subject_key_or_issuer_mismatch" };
            }
            matchedSubject = rowSubject;
        }
        if (pairs.size !== 1 || !matchedSubject)
            return { failed: true, reason: "ambiguous_identities" };
        if (expectedSubject !== undefined && expectedSubject !== matchedSubject)
            return { failed: true, reason: "store_intent_subject_mismatch" };
        return { subject: matchedSubject, failed: false };
    }
    function resolveVerifiedSubjectFromClosedDirs(key, candidateSubject) {
        const verifiedPaths = new Set();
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
            if (candidateSubject !== undefined)
                return { subject: candidateSubject, verifiedPaths, failed: false };
            return { verifiedPaths, failed: true, reason: "no_workspace_dir" };
        }
        // Whenever any workspace directory exists on disk, EVERY existing directory must independently yield a unique
        // (issuer, subject) matching both `key` and any `candidateSubject` stored in the intent.
        let verifiedSubject;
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
    function detachWorkspace(key, app) {
        workspaces.delete(key);
        for (const [digest, target] of sessionRoutes)
            if (target === app)
                sessionRoutes.delete(digest);
    }
    function moveToTrash(key) {
        const source = path.join(directory, key);
        if (!existsSync(source))
            return;
        let destination = path.join(trash, key);
        if (existsSync(destination))
            destination = path.join(trash, `${key}.${Date.now()}.${randomBytes(4).toString("hex")}`);
        renameSync(source, destination);
    }
    function guardWorkspaceDeletionState(key) {
        if (deletedKeySet.has(key))
            throw new IdentityError(410, "该账号已注销，请重新注册");
        if (retiredKeys.has(key))
            throw new IdentityError(410, "该账号正在注销，请稍后重试");
        if (quarantined.has(key))
            throw new IdentityError(409, "该账号注销状态待确认，请联系服务管理员核查");
        if (deleting.has(key))
            throw new IdentityError(410, "该账号正在注销，请稍后重试");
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
    async function load(key) {
        if (closing)
            throw new IdentityError(503, "服务正在重启，请稍后重试");
        guardWorkspaceDeletionState(key);
        const existing = workspaces.get(key);
        if (existing)
            return existing;
        const inFlight = pending.get(key);
        if (inFlight)
            return inFlight;
        if (options.maxWorkspaces && workspaces.size + pending.size >= options.maxWorkspaces)
            throw new IdentityError(503, "工作区容量已满，请联系服务管理员");
        const promise = (async () => {
            const dir = path.join(directory, key);
            // Subject-derived directory names are server-owned; never accept a path from HTTP.
            const keyMaterial = createHmac("sha256", options.key).update("nexbot-workspace-v1:" + key).digest();
            // Every workspace has its own authenticated stream handler and borrows the Core's recognizer.
            const app = await createPersonalApp({ ...options, dictationProvider: primary.dictation.provider ?? null, dictationGlobalLimit, dir, key: keyMaterial, token: randomBytes(32).toString("base64url"),
                listen: false, serviceOrigin: primary.origin, publicCoreId, hostDevice: false, accountWorkspaces: true, isAdmin: false });
            const subject = existingSubject(app);
            if (subject && workspaceKey(String(subject)) !== key) {
                await app.close();
                throw new Error("工作区身份索引不一致");
            }
            try {
                guardWorkspaceDeletionState(key);
            }
            catch (error) {
                await app.close().catch(() => { });
                throw error;
            }
            // Only additional accounts can be deleted from a client; the owner's workspace has no hook and refuses.
            app.identity.isSubjectDeleted = (s) => isDeletedSubject(s);
            app.identity.prepareAccountDelete = (deletingSubject) => {
                if (retiredKeys.has(key))
                    throw new IdentityError(410, "该账号正在注销，请稍后重试");
                if (quarantined.has(key))
                    throw new IdentityError(409, "该账号注销状态待确认，暂不可操作");
                if (deleting.has(key))
                    throw new IdentityError(409, "该账号正在注销，请勿重复操作");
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
                }
                catch (error) {
                    deleting.delete(key);
                    throw error;
                }
            };
            app.identity.cancelAccountDelete = () => {
                try {
                    const parsed = parseIntent(key);
                    if (parsed.kind === "valid" && (parsed.intent.state === "unknown" || parsed.intent.state === "prepared")) {
                        rmSync(intentFile(key), { force: true });
                    }
                }
                finally {
                    deleting.delete(key);
                }
            };
            app.identity.markAccountDeleteUnknown = (deletingSubject) => {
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
                }
                catch (error) {
                    console.error("Failed to persist unknown deletion state for workspace", key, error instanceof Error ? error.message : String(error));
                }
                console.error("Quarantining workspace after uncertain upstream account deletion result; directory preserved for reconciliation", key);
                const task = (async () => {
                    await new Promise((resolve) => setImmediate(resolve));
                    await app.close().catch(() => { });
                })().finally(() => { retiring.delete(task); });
                retiring.add(task);
            };
            app.identity.confirmAccountDelete = (deletingSubject) => {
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
                }
                catch (error) {
                    quarantined.add(key);
                    console.error("Failed to write confirmed deletion intent after upstream 202; workspace remains frozen and quarantined", key, error instanceof Error ? error.message : String(error));
                }
            };
            app.identity.onAccountDeleted = () => retire(key, app);
            workspaces.set(key, app);
            installChannels(app);
            if (channelsReady) {
                app.feishu.start();
                app.wecom.start();
            }
            return app;
        })();
        pending.set(key, promise);
        try {
            return await promise;
        }
        finally {
            pending.delete(key);
        }
    }
    /** Turns off this account's bindings, group claims, codes, memberships and queued Feishu payloads. */
    function forgetFeishu(key, subject) {
        if (!verifyWorkspaceSubject(key, issuer, subject)) {
            console.error("Refusing to purge central Feishu records for unverified subject", key, subject);
            return false;
        }
        try {
            feishuRouter.purgeSubject(issuer, subject);
            return true;
        }
        catch (error) {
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
    function retire(key, app) {
        retiredKeys.add(key);
        deleting.add(key);
        detachWorkspace(key, app);
        let subject;
        let intent = { key, state: "confirmed", at: Date.now() };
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
            }
            else {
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
        }
        catch (error) {
            quarantined.add(key);
            console.error("Failed to prepare confirmed retirement intent; keeping workspace frozen and closing safely", key, error instanceof Error ? error.message : String(error));
        }
        // Let the deletion reply leave the workspace before it closes, while tracking retirement for clean shutdown.
        const task = (async () => {
            try {
                await new Promise((resolve) => setImmediate(resolve));
                try {
                    const liveHarvest = collectObjectsFromStore(app.store);
                    intent.objects = mergeObjects(intent.objects, liveHarvest.keys);
                    if (liveHarvest.failed)
                        intent.inspectFailed = true;
                    if (subjectVerified && !intent.feishuCleaned && intent.subject && forgetFeishu(key, intent.subject))
                        intent.feishuCleaned = true;
                    writeIntent(intent);
                    persistedConfirmed = true;
                }
                catch { /* keep previously collected objects */ }
                try {
                    for (const row of app.store.all("SELECT * FROM personal_connectors WHERE provider IN ('gmail','github') AND credential IS NOT NULL")) {
                        await app.connectors.oauth.disconnect(row).catch(() => { });
                    }
                }
                catch { /* grants expire upstream */ }
                let closeFailed = false;
                try {
                    await app.close();
                }
                catch (error) {
                    closeFailed = true;
                    console.warn("Workspace close failed during account deletion; preserving directory for retry", key, error instanceof Error ? error.message : String(error));
                }
                if (closeFailed || !persistedConfirmed || !subjectVerified || !verifyWorkspaceSubject(key, issuer, intent.subject)) {
                    quarantined.add(key);
                    intent.inspectFailed = true;
                    try {
                        writeIntent(intent);
                    }
                    catch { /* best effort */ }
                    return;
                }
                const closedHarvest = collectObjectsFromClosedDb(path.join(directory, key));
                intent.objects = mergeObjects(intent.objects, closedHarvest.keys);
                if (closedHarvest.failed) {
                    quarantined.add(key);
                    intent.inspectFailed = true;
                    console.warn("Failed to inspect closed workspace database during account deletion; preserving directory for retry", key);
                    try {
                        writeIntent(intent);
                    }
                    catch { /* best effort */ }
                    return;
                }
                if (!intent.feishuCleaned && forgetFeishu(key, intent.subject))
                    intent.feishuCleaned = true;
                delete intent.inspectFailed;
                writeIntent(intent);
                try {
                    moveToTrash(key);
                }
                catch { /* startup recovery will finish moving it */ }
            }
            catch (error) {
                console.warn("Account deletion retirement encountered an error", key, error instanceof Error ? error.message : String(error));
            }
            finally {
                deleting.delete(key);
            }
            await sweep();
        })().finally(() => {
            retiring.delete(task);
        });
        retiring.add(task);
    }
    let sweeping;
    let sweepAgain = false;
    /** Removes moved workspaces and their stored objects ONLY for `confirmed` intents; anything that fails stays for the next sweep. */
    function sweep() {
        if (sweeping) {
            sweepAgain = true;
            return sweeping;
        }
        sweeping = (async () => {
            do {
                sweepAgain = false;
                for (const name of readdirSync(trash)) {
                    if (!/^[a-f0-9]{64}\.json$/.test(name))
                        continue;
                    const key = name.slice(0, 64);
                    if (workspaces.has(key) || pending.has(key) || deleting.has(key) || quarantined.has(key) || existsSync(path.join(directory, key)))
                        continue;
                    const parsed = parseIntent(key);
                    if (parsed.kind !== "valid") {
                        if (parsed.kind === "corrupt") {
                            quarantined.add(key);
                            console.error("Skipping sweep for corrupt deletion intent", key, parsed.reason);
                        }
                        continue;
                    }
                    const intent = parsed.intent;
                    if (intent.state !== "confirmed" || intent.inspectFailed)
                        continue;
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
                            if (!intent.subject)
                                writeIntent({ ...intent, subject: verifiedSubject });
                            continue;
                        }
                        intent.subject = verifiedSubject;
                        intent.feishuCleaned = true;
                        writeIntent(intent);
                    }
                    else if (!intent.subject) {
                        intent.subject = verifiedSubject;
                        writeIntent(intent);
                    }
                    const pendingObjects = intent.objects ?? [];
                    if (pendingObjects.length > 0 && !options.attachmentObjects?.delete) {
                        console.warn("Skipping workspace trash removal because attachmentObjects.delete is not configured", key, pendingObjects.length);
                        continue;
                    }
                    const remaining = [];
                    for (const object of pendingObjects) {
                        try {
                            await options.attachmentObjects.delete(object);
                        }
                        catch {
                            remaining.push(object);
                        }
                    }
                    if (remaining.length) {
                        writeIntent({ ...intent, objects: remaining });
                        continue;
                    }
                    const currentDirs = findClosedWorkspaceDirs(key);
                    if (currentDirs.failed || currentDirs.dirs.some((dir) => !resolved.verifiedPaths.has(dir))) {
                        quarantined.add(key);
                        writeIntent({ ...intent, inspectFailed: true });
                        console.error("Aborting workspace trash removal due to unverified or inaccessible directory", key, currentDirs.failed ? currentDirs.reason : "unverified_directory_appeared");
                        continue;
                    }
                    for (const dir of currentDirs.dirs) {
                        rmSync(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
                    }
                    rmSync(intentFile(key), { force: true });
                    retiredKeys.delete(key);
                }
            } while (sweepAgain && !closing);
        })().catch(() => { }).finally(() => { sweeping = undefined; });
        return sweeping;
    }
    const sweeper = setInterval(() => { if (!closing)
        void sweep(); }, 60 * 60_000);
    sweeper.unref();
    function closeService() {
        if (shutdown)
            return shutdown;
        closing = true;
        clearInterval(feishuRecovery);
        clearInterval(sweeper);
        shutdown = (async () => {
            await Promise.allSettled(pending.values());
            await Promise.allSettled(retiring);
            const closed = await Promise.allSettled([...workspaces.values()].map(app => app.close()));
            await Promise.allSettled(retiring);
            if (sweeping)
                await sweeping.catch(() => { });
            // The primary owns the configured transport. Drain all the borrowing workspaces first.
            await primary.close();
            const failed = closed.find(result => result.status === "rejected");
            if (failed)
                throw failed.reason;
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
            if (!/^[a-f0-9]{64}\.json$/.test(name))
                continue;
            const key = name.slice(0, 64);
            const parsed = parseIntent(key);
            if (parsed.kind === "corrupt") {
                quarantined.add(key);
                console.error("Quarantining workspace due to corrupt deletion intent on startup", key, parsed.reason);
                continue;
            }
            if (parsed.kind !== "valid")
                continue;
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
            }
            else if (subject !== existingIntent.subject || feishuCleaned !== (existingIntent.feishuCleaned === true)) {
                writeIntent({ ...existingIntent, subject, ...(feishuCleaned ? { feishuCleaned: true } : {}) });
            }
        }
        void sweep();
        for (const entry of readdirSync(directory, { withFileTypes: true })) {
            if (!/^[a-f0-9]{64}$/.test(entry.name) || !entry.isDirectory() || lstatSync(path.join(directory, entry.name)).isSymbolicLink())
                throw new Error("工作区目录无效");
            if (quarantined.has(entry.name) || deletedKeySet.has(entry.name))
                continue;
            const intent = parseIntent(entry.name);
            if (intent.kind !== "missing") {
                if (intent.kind === "valid" && intent.intent.state === "confirmed" && !intent.intent.inspectFailed && verifyWorkspaceSubject(entry.name, issuer, intent.intent.subject)) {
                    moveToTrash(entry.name);
                }
                else {
                    quarantined.add(entry.name);
                }
                continue;
            }
            await load(entry.name);
        }
        primary.feishu.start();
        channelsReady = true;
        for (const app of workspaces.values())
            app.feishu.start();
        for (const app of apps())
            app.wecom.start();
        primary.finance.routeGrant = async (grant) => {
            if (closing || grant.issuer !== issuer)
                throw new IdentityError(403, "金融账号的签发方不匹配");
            if (isDeletedSubject(grant.subject))
                throw new IdentityError(410, "该账号已注销，请重新注册");
            const target = existingSubject(primary) === grant.subject ? primary : await load(workspaceKey(grant.subject));
            if (closing)
                throw new IdentityError(503, "服务正在重启");
            const session = await target.finance.accept(grant, () => target.agents.finance().botId, target !== primary);
            target.runtime.startRecovered();
            target.changed();
            return session;
        };
        primary.identity.routeVerified = async (upstream, client) => {
            if (closing)
                throw new IdentityError(503, "服务正在重启，请稍后重试");
            if (isDeletedSubject(upstream.subject))
                throw new IdentityError(410, "该账号已注销，请重新注册");
            const target = existingSubject(primary) === upstream.subject ? primary : await load(workspaceKey(upstream.subject));
            if (closing)
                throw new IdentityError(503, "服务正在重启，请稍后重试");
            const login = target.identity.acceptVerified(upstream, client);
            target.runtime.startRecovered();
            target.changed();
            return login;
        };
        primary.setRequestRouter(async (request, response) => {
            if (closing)
                throw new IdentityError(503, "服务正在重启，请稍后重试");
            const route = new URL(request.url ?? "/", primary.origin).pathname;
            const monitorId = request.method === "POST" && /^\/hooks\/github\/([0-9a-f-]{36})$/i.exec(route)?.[1];
            if (monitorId) {
                const target = apps().find(app => app.store.get("SELECT 1 FROM personal_connector_monitors WHERE id=?", monitorId));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            const scanToken = feishuScanToken(route);
            if (scanToken) {
                const target = apps().find(app => app.feishu.registrationTarget(scanToken));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            if ((route === GOOGLE_CALLBACK || route === GITHUB_CALLBACK) && request.method === "GET") {
                const state = new URL(request.url, primary.origin).searchParams.get("state") ?? "";
                const target = apps().find((app) => app.connectors.oauth.ownsState(state));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            // All password challenges belong to the endpoint, regardless of old cookies.
            const fileId = (request.method === "GET" || request.method === "HEAD") ? cliImageId(route) : undefined;
            if (fileId && new URL(request.url, primary.origin).searchParams.has("ticket")) {
                const target = apps().find((app) => app.store.get("SELECT id FROM cli_agent_images WHERE id=? AND published=1", fileId));
                if (target && target !== primary) {
                    await target.handleRequest(request, response);
                    return true;
                }
            }
            if ((request.method === "GET" || request.method === "HEAD") && route.startsWith(SITE_PREFIX)) {
                const target = apps().find((app) => app.cliRoutes.files.ownsSite(route));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            if (route === "/api/devices/claim" && request.method === "POST") {
                // A Linux pairing code is spent in the workspace that issued it; the claim carries no session.
                const code = (await requestBody(request)).code;
                const target = apps().find((app) => app.gateway.ownsPairingCode(code));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            if (route === "/api/devices/hold-status" && request.method === "GET") {
                const devToken = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
                const target = apps().find((app) => Boolean(app.gateway.authenticateDeviceToken(devToken)));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            if (route === "/api/ext/v1/pair" && request.method === "POST") {
                const code = (await requestBody(request)).code;
                const target = apps().find((app) => app.externalBots.ownsPairingCode(code));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            if (route === "/api/ext/v1/signal" && request.method === "GET") {
                const rawKey = request.headers["x-nexbot-signal-key"];
                const signalKey = typeof rawKey === "string" ? rawKey.trim() : "";
                const target = apps().find((app) => app.externalBots.ownsSignalKey(signalKey));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            if (route.startsWith("/api/ext/v1/")) {
                const extToken = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
                const target = apps().find((app) => app.externalBots.ownsToken(extToken));
                if (!target || target === primary)
                    return false;
                await target.handleRequest(request, response);
                return true;
            }
            if (["/api/auth/start", "/api/auth/respond", "/api/auth/poll", "/api/auth/callback", "/api/client/identity", "/api/client/downloads", "/api/client/update"].includes(route) || route.startsWith("/api/client/installer/") || !route.startsWith("/api/"))
                return false;
            let token = request.headers.authorization?.replace(/^Bearer /, "") ?? request.headers.cookie?.split(";").map((part) => part.trim()).find((part) => part.startsWith("nex="))?.slice(4) ?? "";
            if (route === "/api/session" && request.method === "POST")
                token = String((await requestBody(request)).token ?? "");
            const target = workspaceForSession(token);
            if (!target || target === primary)
                return false;
            // The chosen Core still checks expiry, revocation, membership and upstream status.
            await target.handleRequest(request, response);
            return true;
        });
        primary.server.removeListener("upgrade", primary.handleUpgrade);
        primary.server.on("upgrade", (request, socket, head) => {
            const bearer = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
            const pathname = (request.url ?? "").split("?")[0];
            if (pathname === CLI_STREAM_PATH || request.url === DICTATION_PATH || pathname === COMPUTER_STREAM_PATH) {
                // Browser streams use the nex cookie. The workspace owning that session authenticates the upgrade.
                if (closing) {
                    socket.destroy();
                    return;
                }
                const token = bearer || request.headers.cookie?.split(";").map((part) => part.trim()).find((part) => part.startsWith("nex="))?.slice(4) || "";
                const target = workspaceForSession(token);
                (target ?? primary).handleUpgrade(request, socket, head);
                return;
            }
            const token = bearer;
            if (closing || !token || token.length > 200) {
                socket.destroy();
                return;
            }
            const digest = hash(token);
            const target = apps().find((app) => app.store.get("SELECT id FROM device_credentials WHERE access_hash=? AND status='active' AND access_expires_at>?", digest, Date.now()));
            if (!target) {
                socket.destroy();
                return;
            }
            target.gateway.handleUpgrade(request, socket, head);
        });
        primary.dictation.provider?.warmup?.();
        return { ...primary, workspaces, feishuRouter, close: closeService };
    }
    catch (error) {
        await closeService();
        throw error;
    }
}
