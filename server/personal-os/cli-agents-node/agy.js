import { randomUUID } from "node:crypto";
import { mkdir, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { CLI_LIMITS, CLI_MODEL_LIMITS, CLI_EFFORTS, SUMMARY_MAX, SKILL_LIMIT, skillCommandName, cliRef, isCliEffort, parseDeviceCliMessage, resolveCliEffort, truncateUtf8, } from "../../../shared/cli-agents.ts";
import { downloadCliMedia } from "./attachment-download.ts";
import { CLI_IMAGE_PREFIX, mapCliImageLinks, videoExtensionForMime } from "../../../shared/cli-images.ts";
import { isInsideDir, isSafeAutoApproveNexCommand, sessionInstruction, } from "./team-cli.ts";
import { execCli } from "../../procs.ts";
import { AgyAcp, AgyAcpError } from "./agy-acp.ts";
import { ElicitationAnswerError, elicitationContent, elicitationFields, elicitationQuestions } from "./agy-elicitation.ts";
import { agyArray, agyDesktopWriters, agyJson, agyLastStep, agyModelId, agyProxyEnvironment, agyRecord, agyString, agyTranscript, agyWriters, deleteAgyConversation, isAgyId, scanAgyHistory, setAgyArchived, } from "./agy-native.ts";
import { revisedUserText } from "./regeneration.ts";
import { appendItemText, buildAssistantItem, buildNoticeItem, buildThinkingItem, buildToolItem, buildUserItem, clipUnits, updateToolItem } from "./items.ts";
import { TranscriptReader } from "./reader.ts";
import { AccountConfigError, HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, stripEnvVars } from "./accounts.ts";
import { AGY_MODELS_TIMEOUT_MS, agyIsolationEnv, readAgyTokenFile, remainingTimeoutMs, sameAgyDirIdentity, withAgyIsolatedHome } from "./agy-profile.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import { allocateOverlaySeq, overlayPage } from "./session-ledger.ts";
const IDLE_MS = 5 * 60_000;
/** Collaboration workers wait for the lead's next message (review fixes, rechecks); a cold resume costs a backend boot. */
export const AGY_WORKER_IDLE_MS = 60 * 60_000;
/** Opening a conversation boots the backend, signs in and fetches models (≈3 s) before a resume loads the whole
 * trajectory; the 8 s default for ordinary requests timed out on a long worker session (2026-12-01). */
export const AGY_SESSION_OPEN_MS = 120_000;
const REQUEST_MS = 5 * 60_000;
const CANCEL_GRACE_MS = 6000;
// Keep an unsaved turn intact for cursor paging; release it on native settlement.
const MAX_RECENT_TURNS = 8;
const MODEL_TTL = 60_000;
const MODEL_DISK_TTL = 7 * 24 * 60 * 60_000;
const MODEL_CACHE_MAX_BYTES = 512 * 1024;
const EFFORT_SUFFIX = /-(low|medium|high|xhigh|max)$/;
export class AgyError extends Error {
    code;
    constructor(code, message) {
        super(message);
        this.code = code;
    }
}
function safeError(error) {
    const message = error instanceof Error ? error.message : "";
    if ((error instanceof AgyAcpError && error.rpcCode === -32000 && /auth/i.test(message)) || /sign.?in|authenticat|logged in|invalid_grant|oauth/i.test(message)) {
        return "请先在该电脑运行 agy 登录 Google";
    }
    // Service errors sometimes embed URLs with sign-in or request tokens.
    if (/https?:\/\/|token=|authorization:/i.test(message))
        return "Antigravity CLI 请求失败";
    return clipUnits(message.replace(/\s+/g, " ").trim(), CLI_LIMITS.turnError) || "Antigravity CLI 请求失败";
}
function operationError(error) {
    if (error instanceof AgyError)
        return error;
    if (error instanceof AgyAcpError && error.rpcCode === -32002)
        return new AgyError("not_found", "Antigravity CLI 找不到原会话");
    return new AgyError("invalid", safeError(error));
}
function agyModelSlug(value) {
    return value.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
}
export function modelsFromOutput(output, configured, configuredEffort) {
    const models = new Map();
    const configuredTrimmed = configured.trim();
    const configuredSlug = configuredTrimmed ? agyModelSlug(configuredTrimmed) : "";
    let current;
    let currentEffort;
    let exactMatch = false;
    for (const line of output.split(/\r?\n/)) {
        const [raw, label] = line.trim().split(/\t+/);
        const id = agyModelId(raw);
        if (!id || !label)
            continue;
        const variant = EFFORT_SUFFIX.exec(id)?.[1];
        const base = variant ? id.slice(0, -(variant.length + 1)) : id;
        const model = models.get(base) ?? { id: base, label: clipUnits(label.replace(/\s+\([^)]*\)$/, ""), CLI_MODEL_LIMITS.label) || base, efforts: [] };
        if (variant && !model.efforts?.includes(variant))
            model.efforts?.push(variant);
        models.set(base, model);
        if (configuredTrimmed) {
            if (configuredTrimmed === id || configuredTrimmed === label || configuredSlug === id || configuredSlug === agyModelSlug(label)) {
                current = base;
                currentEffort = variant;
                exactMatch = true;
            }
            else if (!exactMatch && (configuredTrimmed === base || configuredSlug === base)) {
                current = base;
            }
        }
    }
    const rows = [...models.values()].slice(0, CLI_MODEL_LIMITS.models);
    for (const row of rows)
        row.efforts = CLI_EFFORTS.agy.filter((effort) => row.efforts?.includes(effort));
    if (!currentEffort && configuredTrimmed) {
        const paren = /\((low|medium|high|xhigh|max)\)\s*$/i.exec(configuredTrimmed)?.[1]?.toLowerCase();
        if (paren && isCliEffort("agy", paren))
            currentEffort = paren;
    }
    if (isCliEffort("agy", configuredEffort))
        currentEffort = configuredEffort;
    return { models: rows, ...(current ? { current } : {}), ...(currentEffort ? { currentEffort } : {}) };
}
function parseCachedModelCatalog(raw) {
    const obj = agyRecord(raw);
    const rawModels = agyArray(obj.models);
    const models = [];
    for (const item of rawModels) {
        if (models.length >= CLI_MODEL_LIMITS.models)
            break;
        const row = agyRecord(item);
        const id = agyModelId(row.id);
        const label = clipUnits(agyString(row.label), CLI_MODEL_LIMITS.label);
        if (!id || !label)
            continue;
        const efforts = agyArray(row.efforts)
            .filter((effort) => typeof effort === "string" && isCliEffort("agy", effort));
        models.push({
            id,
            label,
            ...(efforts.length ? { efforts: CLI_EFFORTS.agy.filter((effort) => efforts.includes(effort)) } : { efforts: [] }),
        });
    }
    if (!models.length)
        return null;
    const current = agyModelId(obj.current);
    const rawEffort = agyString(obj.currentEffort);
    const currentEffort = isCliEffort("agy", rawEffort) ? rawEffort : undefined;
    return { models, ...(current ? { current } : {}), ...(currentEffort ? { currentEffort } : {}) };
}
function chosenConfig(response, id, category) {
    return agyArray(response.configOptions).map(agyRecord).find((option) => option.id === id || option.category === category) ?? {};
}
export function agyOptionValues(options) {
    const out = [];
    const visit = (entries) => {
        for (const entry of agyArray(entries)) {
            if (typeof entry === "string") {
                if (entry)
                    out.push(entry);
                continue;
            }
            const record = agyRecord(entry);
            const value = agyString(record.value);
            if (value)
                out.push(value);
            if (Array.isArray(record.options))
                visit(record.options);
        }
    };
    visit(options);
    return out;
}
function nativeModel(response) {
    const config = chosenConfig(response, "model", "model");
    return agyModelId(config.currentValue ?? agyRecord(response.models).currentModelId);
}
/** Resolve only signed NexAgent media from the bound Core. Never put their ticket in AGY's transcript. */
async function promptContent(text, origin, acceptsImages) {
    const media = new Map();
    const boundOrigin = URL.canParse(origin) ? new URL(origin).origin : "";
    const clean = mapCliImageLinks(text, (id, original) => {
        const url = URL.canParse(original) ? new URL(original) : null;
        if (url?.origin === boundOrigin && !url.username && !url.password && url.searchParams.has("ticket"))
            media.set(id, url);
        return CLI_IMAGE_PREFIX + id;
    });
    if (media.size > 5)
        throw new AgyError("too_large", "最多添加 5 张图片");
    const videoPaths = [];
    const attachments = [];
    for (const [id, url] of media.entries()) {
        const { bytes, mimeType, isVideo } = await downloadCliMedia(url).catch(() => {
            throw new AgyError("invalid", "Antigravity CLI 无法读取媒体文件，请重新上传");
        });
        if (!isVideo && !acceptsImages)
            throw new AgyError("invalid", "当前 Antigravity CLI 模型不支持图片");
        if (isVideo) {
            const dir = path.join(os.tmpdir(), "nexbot-attachments", "agy-videos");
            await mkdir(dir, { recursive: true });
            const target = path.join(dir, `${id}.${videoExtensionForMime(mimeType)}`);
            await writeFile(target, bytes, { mode: 0o600 });
            videoPaths.push(path.resolve(target));
        }
        else {
            attachments.push({ type: "image", mimeType, data: bytes.toString("base64") });
        }
    }
    const promptText = videoPaths.length ? `${clean}\n\n${videoPaths.map((p) => `附件视频：${p}`).join("\n")}` : clean;
    return { text: clean, prompt: [{ type: "text", text: promptText }, ...attachments] };
}
export class AgyRuntime {
    options;
    enabled = false;
    disposed = false;
    sessions = new Map();
    native = new Map();
    processes = new Set();
    requests = new Map();
    writers = { sessions: new Set(), unknown: true };
    desktopWriters = { sessions: new Set(), unknown: true };
    writersAt = 0;
    writersRefresh;
    catalogs = new Map();
    refreshingCatalogs = new Set();
    diskCacheWrite = Promise.resolve();
    connectingDirs = new Map();
    extraDirs = [];
    scans;
    scanErrors = new Map();
    constructor(options) {
        this.options = options;
    }
    enable() { this.enabled = true; }
    setExtraDirs(dirs) {
        this.extraDirs = dirs.filter((d) => d && d !== this.options.dir && d !== this.options.desktopDir);
    }
    async stopSession(id) {
        const session = this.sessions.get(id);
        if (!session)
            return false;
        clearTimeout(session.idle);
        await this.retire(session);
        this.sessions.delete(id);
        this.options.changed();
        return true;
    }
    proxyEnvironment() {
        if (this.options.teamConfig?.().networkProxy === "off")
            return Promise.resolve({});
        return agyProxyEnvironment(this.options.platform, this.options.env);
    }
    async scan() {
        if (this.disposed || (!this.enabled && !this.options.desktopDir))
            return;
        this.scans ??= (async () => {
            const { dir, desktopDir, platform } = this.options;
            const scanDirs = [dir, ...this.extraDirs];
            this.scanErrors.clear();
            let firstError;
            const recordDirErr = (scanDir) => (error) => {
                firstError ??= error;
                const resolved = path.resolve(scanDir);
                if (!this.scanErrors.has(resolved))
                    this.scanErrors.set(resolved, error);
            };
            const [cliLists, desktop] = await Promise.all([
                this.enabled ? Promise.all(scanDirs.map((d) => {
                    const onErr = recordDirErr(d);
                    return scanAgyHistory(d, platform, false, onErr).catch((error) => { onErr(error); return []; });
                })) : Promise.resolve([]),
                desktopDir ? (() => {
                    const onErr = recordDirErr(desktopDir);
                    return scanAgyHistory(desktopDir, platform, true, onErr).catch((error) => { onErr(error); return []; });
                })() : [],
            ]);
            const cli = cliLists.flat();
            // The CLI also indexes desktop-only IDs. Prefer the App's actual history
            // over a CLI summary with no local transcript.
            this.native = new Map(cli.map(entry => [entry.row.nativeId, entry]));
            for (const entry of desktop) {
                const id = entry.row.nativeId;
                const owner = this.sessions.get(id);
                if (owner ? owner.dir === desktopDir : !this.native.get(id)?.row.transcript)
                    this.native.set(id, entry);
            }
            if (this.writersAt === 0)
                await this.refreshWriters();
            else if (Date.now() - this.writersAt > 5000)
                this.scheduleWritersRefresh();
            if (firstError !== undefined)
                throw firstError;
        })().finally(() => { this.scans = undefined; });
        await this.scans;
    }
    rows() {
        const rows = new Map();
        for (const [id, { row, working }] of this.native) {
            if (row.configDir === this.options.desktopDir) {
                const held = this.desktopWriters.sessions.has(id.toLowerCase());
                const next = {
                    ...row,
                    state: working ? "running" : held ? "idle" : "stopped",
                    ...(working || held ? { liveIn: "desktop" } : {}),
                    ...(this.desktopWriters.unknown ? { writerUnknown: true } : {}),
                };
                if (working || held)
                    delete next.archived;
                rows.set(id, next);
                continue;
            }
            const key = id.toLowerCase();
            const explicit = this.writers.sessions.has(key);
            const writerPids = explicit ? this.writers.pidsBySession?.get(key) : undefined;
            const next = {
                ...row,
                state: working && (explicit || this.writers.unknown) ? "running" : explicit ? "idle" : "stopped",
                ...(explicit ? { liveIn: "terminal" } : {}),
                ...(writerPids?.length ? { localProcess: { pids: [...writerPids] } } : {}),
                ...(!explicit && this.writers.unknown ? { writerUnknown: true } : {}),
            };
            if (working || explicit)
                delete next.archived;
            rows.set(id, next);
        }
        for (const [id, session] of this.sessions) {
            const row = rows.get(id);
            const waiting = [...this.requests.values()].some((request) => request.session === session);
            rows.set(id, {
                engine: "agy", nativeId: id, cwd: session.cwd, configDir: session.dir,
                title: row?.title || session.title || path.basename(session.cwd),
                state: waiting ? "waiting" : session.active ? "running" : "idle",
                sendVia: "acp", liveIn: "background", transcript: row?.transcript ?? "",
                ...(row?.createdAt ? { createdAt: row.createdAt } : {}),
                lastActivityAt: Math.max(session.at, row?.lastActivityAt ?? 0),
                ...(session.model ? { model: session.model } : {}),
            });
        }
        return [...rows.values()];
    }
    hasRequest(id) { return this.requests.has(id); }
    hasManagedSession(id) { return this.sessions.has(id); }
    /** Live OS PIDs of NexBot-managed AGY ACP child processes (device-only). */
    ownedPids() {
        const pids = new Set();
        for (const proc of this.processes)
            if (proc.pid)
                pids.add(proc.pid);
        return pids;
    }
    /** Forces one on-demand refresh of external AGY CLI/Desktop writer processes (used only on native caller miss). */
    async refreshWritersNow() {
        if (this.disposed || (!this.enabled && !this.options.desktopDir))
            return;
        await this.refreshWriters();
    }
    commands(id) { return this.sessions.get(id)?.commands ?? []; }
    hasActiveSessionForDir(dir) {
        const target = normalizeFsKey(dir, this.options.platform);
        if ((this.connectingDirs.get(target) ?? 0) > 0)
            return true;
        for (const session of this.sessions.values()) {
            if (normalizeFsKey(session.dir, this.options.platform) === target)
                return true;
        }
        return false;
    }
    async withConnectingDir(dir, fn) {
        const key = normalizeFsKey(dir, this.options.platform);
        const prev = this.connectingDirs.get(key) ?? 0;
        if (prev === 0)
            this.options.assertCanConnectDir?.(dir);
        this.connectingDirs.set(key, prev + 1);
        try {
            return await fn();
        }
        finally {
            const next = (this.connectingDirs.get(key) ?? 1) - 1;
            if (next <= 0)
                this.connectingDirs.delete(key);
            else
                this.connectingDirs.set(key, next);
        }
    }
    relink() {
        for (const { wire } of this.requests.values())
            this.options.emit({ type: "cli.request", ...wire });
    }
    async close() {
        this.disposed = true;
        for (const session of this.sessions.values())
            clearTimeout(session.idle);
        for (const request of this.requests.values())
            this.finishRequest(request, "gone");
        this.sessions.clear();
        await Promise.allSettled([...this.processes].map((acp) => acp.close()));
    }
    normalizeTarget(target) {
        if (!target)
            return { dir: this.options.dir };
        if (typeof target === "string")
            return { dir: target || this.options.dir };
        return {
            dir: target.dir || this.options.dir,
            builtIn: target.builtIn,
            ...(target.accountId ? { accountId: target.accountId } : {}),
        };
    }
    async models(target, deadlineAt) {
        if (!this.enabled)
            return { models: [] };
        const resolved = this.normalizeTarget(target);
        const key = resolved.dir;
        const isolated = this.isIsolatedTarget(key, resolved);
        const normKey = normalizeFsKey(key, this.options.platform);
        const cacheKey = isolated
            ? (resolved.accountId ? `acc:${resolved.accountId}:${normKey}` : `iso:${normKey}`)
            : normKey;
        let tokenKey;
        let verifiedDir;
        if (isolated) {
            if (this.options.verifyIsolatedDir) {
                try {
                    const id = await this.options.verifyIsolatedDir(key, resolved.accountId);
                    if (id)
                        verifiedDir = id;
                }
                catch (error) {
                    this.catalogs.delete(cacheKey);
                    void this.deleteDiskModelCache(cacheKey);
                    if (error instanceof AgyError)
                        throw error;
                    const code = error instanceof AccountConfigError ? error.code : "conflict";
                    throw new AgyError(code, error instanceof Error ? error.message : "账号目录无效或发生冲突");
                }
            }
            const token = await readAgyTokenFile(verifiedDir?.effectiveReal ?? key, this.options.env, this.options.platform);
            if (!token) {
                this.catalogs.delete(cacheKey);
                void this.deleteDiskModelCache(cacheKey);
                throw new AgyError("invalid", "无法读取 Antigravity 模型。请检查此电脑的 agy 登录状态");
            }
            tokenKey = `${token.fileName}:${token.fingerprint}`;
        }
        const now = Date.now();
        const cached = this.catalogs.get(cacheKey);
        if (cached && cached.until > now && (!isolated || cached.tokenKey === tokenKey)) {
            return cached.result;
        }
        const persisted = await this.readDiskModelCache(cacheKey, isolated ? tokenKey : undefined, now);
        if (persisted) {
            this.catalogs.set(cacheKey, {
                until: now + MODEL_TTL,
                ...(tokenKey ? { tokenKey } : {}),
                result: Promise.resolve(persisted),
            });
            this.scheduleModelRefresh(cacheKey, key, isolated, resolved.accountId, tokenKey, verifiedDir);
            return persisted;
        }
        const result = this.readModels(key, isolated, resolved.accountId, deadlineAt);
        this.catalogs.set(cacheKey, { until: now + MODEL_TTL, ...(tokenKey ? { tokenKey } : {}), result });
        try {
            const catalog = await result;
            const stillValid = await this.validateCatalogAfterFetch(key, isolated, resolved.accountId, tokenKey, verifiedDir, catalog);
            if (this.catalogs.get(cacheKey)?.result === result) {
                if (!stillValid) {
                    this.catalogs.delete(cacheKey);
                }
                else {
                    void this.writeDiskModelCache(cacheKey, catalog, isolated ? tokenKey : undefined);
                }
            }
            return catalog;
        }
        catch (error) {
            if (this.catalogs.get(cacheKey)?.result === result)
                this.catalogs.delete(cacheKey);
            throw error;
        }
    }
    async validateCatalogAfterFetch(key, isolated, accountId, tokenKey, verifiedDir, catalog) {
        if (!catalog.models.length)
            return false;
        if (!isolated)
            return true;
        let latestDir = verifiedDir?.effectiveReal ?? key;
        let dirOk = true;
        if (this.options.verifyIsolatedDir) {
            try {
                const afterId = await this.options.verifyIsolatedDir(key, accountId);
                if (verifiedDir || afterId) {
                    if (!sameAgyDirIdentity(verifiedDir, afterId ?? undefined))
                        dirOk = false;
                    else
                        latestDir = afterId.effectiveReal;
                }
            }
            catch {
                dirOk = false;
            }
        }
        const latest = dirOk ? await readAgyTokenFile(latestDir, this.options.env, this.options.platform) : null;
        const latestKey = latest ? `${latest.fileName}:${latest.fingerprint}` : undefined;
        return Boolean(latestKey && latestKey === tokenKey);
    }
    scheduleModelRefresh(cacheKey, key, isolated, accountId, tokenKey, verifiedDir) {
        if (this.disposed || this.refreshingCatalogs.has(cacheKey))
            return;
        this.refreshingCatalogs.add(cacheKey);
        void this.readModels(key, isolated, accountId)
            .then(async (catalog) => {
            if (this.disposed)
                return;
            const stillValid = await this.validateCatalogAfterFetch(key, isolated, accountId, tokenKey, verifiedDir, catalog);
            if (!stillValid)
                return;
            this.catalogs.set(cacheKey, {
                until: Date.now() + MODEL_TTL,
                ...(tokenKey ? { tokenKey } : {}),
                result: Promise.resolve(catalog),
            });
            await this.writeDiskModelCache(cacheKey, catalog, isolated ? tokenKey : undefined);
        })
            .catch(() => undefined)
            .finally(() => {
            this.refreshingCatalogs.delete(cacheKey);
        });
    }
    async readDiskCacheEntries() {
        const file = this.options.modelCacheFile;
        if (!file)
            return {};
        try {
            const info = await stat(file);
            if (!info.isFile() || info.size > MODEL_CACHE_MAX_BYTES)
                return {};
            const parsed = agyRecord(JSON.parse(await readFile(file, "utf8")));
            const rawEntries = agyRecord(parsed.entries);
            const out = {};
            for (const [k, v] of Object.entries(rawEntries)) {
                const entry = agyRecord(v);
                const savedAt = typeof entry.savedAt === "number" && Number.isFinite(entry.savedAt) ? entry.savedAt : 0;
                const catalog = parseCachedModelCatalog(entry.catalog);
                if (!savedAt || !catalog)
                    continue;
                const tokenKey = typeof entry.tokenKey === "string" && entry.tokenKey ? entry.tokenKey : undefined;
                out[k] = { savedAt, ...(tokenKey ? { tokenKey } : {}), catalog };
            }
            return out;
        }
        catch {
            return {};
        }
    }
    async readDiskModelCache(cacheKey, tokenKey, now) {
        if (!this.options.modelCacheFile)
            return null;
        const entries = await this.readDiskCacheEntries();
        const entry = entries[cacheKey];
        if (!entry)
            return null;
        if (now - entry.savedAt > MODEL_DISK_TTL)
            return null;
        if (tokenKey !== undefined && entry.tokenKey !== tokenKey)
            return null;
        return entry.catalog;
    }
    mutateDiskModelCache(mutate) {
        const file = this.options.modelCacheFile;
        if (!file || this.disposed)
            return Promise.resolve();
        const run = async () => {
            if (this.disposed)
                return;
            const entries = await this.readDiskCacheEntries();
            const cutoff = Date.now() - MODEL_DISK_TTL;
            for (const [k, entry] of Object.entries(entries)) {
                if (entry.savedAt < cutoff)
                    delete entries[k];
            }
            mutate(entries);
            const dir = path.dirname(file);
            await mkdir(dir, { recursive: true });
            const tmp = path.join(dir, `.agy-models-cache-${randomUUID()}.tmp`);
            try {
                await writeFile(tmp, JSON.stringify({ entries }), { mode: 0o600 });
                await rename(tmp, file);
            }
            catch {
                await rm(tmp, { force: true }).catch(() => undefined);
            }
        };
        this.diskCacheWrite = this.diskCacheWrite.then(run, run).catch(() => undefined);
        return this.diskCacheWrite;
    }
    writeDiskModelCache(cacheKey, catalog, tokenKey) {
        return this.mutateDiskModelCache((entries) => {
            entries[cacheKey] = {
                savedAt: Date.now(),
                ...(tokenKey ? { tokenKey } : {}),
                catalog,
            };
        });
    }
    deleteDiskModelCache(cacheKey) {
        return this.mutateDiskModelCache((entries) => {
            delete entries[cacheKey];
        });
    }
    async readModels(dir, isolated, accountId, deadlineAt) {
        const fail = () => new AgyError("invalid", "无法读取 Antigravity 模型。请检查此电脑的 agy 登录状态");
        const hasExternalDeadline = deadlineAt !== undefined;
        const effectiveDeadline = deadlineAt ?? (Date.now() + AGY_MODELS_TIMEOUT_MS);
        const budgetForAttempt = (attempt) => {
            if (!hasExternalDeadline && attempt === 0)
                return AGY_MODELS_TIMEOUT_MS;
            return remainingTimeoutMs(effectiveDeadline, AGY_MODELS_TIMEOUT_MS);
        };
        const executable = await this.options.executable();
        const [settings, proxy] = await Promise.all([agyJson(path.join(dir, "settings.json")), this.proxyEnvironment()]);
        const configured = agyString(settings.model);
        const configuredEffort = agyString(settings.effort);
        const run = (args, env, attempt, cwd) => {
            const timeout = budgetForAttempt(attempt);
            if (timeout === null)
                return Promise.reject(fail());
            return new Promise((resolve, reject) => {
                execCli(executable, args, {
                    ...(cwd ? { cwd } : {}),
                    env,
                    timeout,
                    maxBuffer: 1024 * 1024,
                }, (error, out) => {
                    const catalog = modelsFromOutput(out, configured, configuredEffort);
                    if (!error && catalog.models.length)
                        resolve(catalog);
                    else
                        reject(fail());
                });
            });
        };
        if (isolated) {
            const verifyIsolated = this.options.verifyIsolatedDir;
            const verifyDir = verifyIsolated ? () => verifyIsolated(dir, accountId) : undefined;
            for (let attempt = 0; attempt < 2; attempt += 1) {
                if (budgetForAttempt(attempt) === null)
                    throw fail();
                const res = await withAgyIsolatedHome({ appDataDir: dir, baseEnv: this.options.env, platform: this.options.platform, proxyEnv: proxy, verifyDir }, ({ home, logFile, env }) => run(["--log-file", logFile, "models"], env, attempt, home));
                if (res.kind === "ok")
                    return res.value;
                if (res.kind === "conflict")
                    throw new AgyError("conflict", "账号目录无效或发生冲突");
                if (res.kind === "no_token")
                    throw fail();
            }
            throw fail();
        }
        const env = this.isolatedBaseEnv(dir, { ...proxy, AGY_CLI_DISABLE_AUTO_UPDATE: "true" }, false);
        return run(["models"], env, 0);
    }
    async start(cwd, settings, team, target) {
        const resolved = this.normalizeTarget(target);
        const session = this.session("", cwd, settings, resolved.dir, Boolean(team), resolved.builtIn, resolved.accountId);
        await this.withConnectingDir(session.dir, async () => {
            const acp = await this.connect(session, false);
            if (this.disposed) {
                this.processes.delete(acp);
                if (session.acp === acp)
                    session.acp = undefined;
                void acp.close().catch(() => { });
                throw new AgyError("paused", "本机控制已暂停");
            }
            this.sessions.set(session.id, session);
        });
        this.armIdle(session);
        this.options.changed();
        return session.id;
    }
    async resume(row, settings, target) {
        if (!isAgyId(row.nativeId))
            throw new AgyError("not_found", "找不到 Antigravity CLI 会话");
        const known = this.sessions.get(row.nativeId);
        if (known) {
            if (!known.isWorker && this.options.isWorker?.(row.nativeId))
                known.isWorker = true;
            if (!Object.keys(settings).length)
                return;
            if (known.active)
                throw new AgyError("busy", "等当前轮结束后再更改 Antigravity 设置");
            const acp = await this.connect(known, true);
            try {
                const effectiveSettings = settings.model && settings.effort === undefined && known.settings.effort
                    ? { ...settings, effort: known.settings.effort }
                    : settings;
                await this.configure(known, acp, effectiveSettings);
            }
            catch (error) {
                throw operationError(error);
            }
            finally {
                this.armIdle(known);
                this.options.changed();
            }
            return;
        }
        const session = this.session(row.nativeId, row.cwd, settings, target?.dir || row.configDir, Boolean(this.options.isWorker?.(row.nativeId)), target?.builtIn, target?.accountId);
        await this.withConnectingDir(session.dir, async () => {
            const acp = await this.connect(session, true);
            if (this.disposed) {
                this.processes.delete(acp);
                if (session.acp === acp)
                    session.acp = undefined;
                void acp.close().catch(() => { });
                throw new AgyError("paused", "本机控制已暂停");
            }
            this.sessions.set(session.id, session);
        });
        this.armIdle(session);
        this.options.changed();
    }
    async refreshAfterMutation(targetDir) {
        try {
            await this.scan();
        }
        catch (error) {
            const targetErr = this.scanErrors.get(path.resolve(targetDir));
            if (targetErr !== undefined)
                throw targetErr;
            if (!this.scanErrors.size)
                throw error;
            // Another account directory failed to scan, while `targetDir` succeeded — do not fail this completed mutation.
        }
    }
    /** Natively archives or restores an Antigravity conversation in `annotations/<id>.pbtxt`. */
    async archiveSession(id, dir, archived) {
        if (!isAgyId(id))
            throw new AgyError("not_found", "找不到 Antigravity 会话");
        const session = this.sessions.get(id);
        if (archived) {
            if (session?.active)
                throw new AgyError("busy", "会话正在运行，请先停止后再归档");
            if (session) {
                clearTimeout(session.idle);
                await this.retire(session);
                this.sessions.delete(id);
            }
        }
        const targetDir = dir || this.sessionDir(id);
        await setAgyArchived(targetDir, id, archived);
        await this.refreshAfterMutation(targetDir);
        this.options.changed();
    }
    /** Permanently deletes a local Antigravity conversation after confirming no live writer holds it. */
    async deleteSession(id, dir) {
        if (!isAgyId(id))
            throw new AgyError("not_found", "找不到 Antigravity 会话");
        const session = this.sessions.get(id);
        if (session?.active)
            throw new AgyError("busy", "会话正在运行，请先停止后再删除");
        const targetDir = dir || this.sessionDir(id);
        await this.requireAvailableWriter(id, targetDir);
        if (session) {
            clearTimeout(session.idle);
            await this.retire(session);
            this.sessions.delete(id);
        }
        await deleteAgyConversation(targetDir, id);
        await this.refreshAfterMutation(targetDir);
        this.options.changed();
    }
    async requireAvailableWriter(id, dir = this.sessionDir(id)) {
        await this.refreshWriters();
        if (dir === this.options.desktopDir) {
            // An open ACP client holds its own native presence lock during handoff.
            const locked = this.desktopWriters.unknown || this.desktopWriters.sessions.has(id.toLowerCase()) || this.native.get(id)?.working;
            if (this.writers.sessions.has(id.toLowerCase()) || (!this.sessions.get(id)?.acp && locked)) {
                throw new AgyError("open_elsewhere", "请先在 Antigravity 桌面端结束并关闭此会话");
            }
            return;
        }
        if (this.writers.unknown || this.writers.sessions.has(id.toLowerCase())) {
            throw new AgyError("open_elsewhere", "请先退出电脑上打开此会话的 Antigravity CLI");
        }
    }
    scheduleWritersRefresh() {
        if (this.writersRefresh || this.disposed)
            return;
        const prevKey = `${this.writers.unknown}:${[...this.writers.sessions].sort().join(",")}|${this.desktopWriters.unknown}:${[...this.desktopWriters.sessions].sort().join(",")}`;
        this.writersRefresh = this.refreshWriters()
            .then(() => {
            if (this.disposed)
                return;
            const nextKey = `${this.writers.unknown}:${[...this.writers.sessions].sort().join(",")}|${this.desktopWriters.unknown}:${[...this.desktopWriters.sessions].sort().join(",")}`;
            if (nextKey !== prevKey)
                this.options.changed();
        })
            .catch(() => { })
            .finally(() => { this.writersRefresh = undefined; });
    }
    async refreshWriters() {
        const pids = new Set();
        for (const process of this.processes)
            if (process.pid)
                pids.add(process.pid);
        [this.writers, this.desktopWriters] = await Promise.all([
            (this.options.writers ?? agyWriters)(this.options.platform, pids),
            this.options.desktopDir && [...this.native.values()].some(entry => entry.row.configDir === this.options.desktopDir)
                ? agyDesktopWriters(this.options.desktopDir, this.options.platform) : { sessions: new Set(), unknown: true },
        ]);
        this.writersAt = Date.now();
    }
    sessionDir(id) {
        return this.sessions.get(id)?.dir ?? this.native.get(id)?.row.configDir ?? this.options.dir;
    }
    profileArgs(dir, isolated) {
        if (isolated !== true && dir === this.options.desktopDir)
            return ["--app-data-dir=antigravity"];
        if (isolated ?? this.isIsolatedDir(dir)) {
            const api = this.options.platform === "win32" ? path.win32 : path.posix;
            return ["--gemini-dir", api.dirname(dir), "--app-data-dir", api.basename(dir) || "antigravity-cli"];
        }
        return [];
    }
    isIsolatedDir(dir) {
        if (!dir || dir === this.options.dir || dir === this.options.desktopDir)
            return false;
        const key = normalizeFsKey(dir, this.options.platform);
        if (this.options.dir && key === normalizeFsKey(this.options.dir, this.options.platform))
            return false;
        if (this.options.desktopDir && key === normalizeFsKey(this.options.desktopDir, this.options.platform))
            return false;
        return true;
    }
    isIsolatedTarget(dir, target) {
        if (target?.builtIn === false)
            return true;
        if (target?.builtIn === true)
            return false;
        return this.isIsolatedDir(dir);
    }
    isolatedBaseEnv(dir, overrides, isolated) {
        const env = { ...this.options.env };
        if (isolated ?? this.isIsolatedDir(dir)) {
            stripEnvVars(env, HOST_AUTH_STRIP_ENV_VARS, this.options.platform);
        }
        const cleanOverrides = {};
        for (const [k, v] of Object.entries(overrides)) {
            if (v !== undefined)
                cleanOverrides[k] = v;
        }
        assignEnvVars(env, cleanOverrides, this.options.platform);
        return env;
    }
    profileEnv(dir, isolated) {
        if (!(isolated ?? this.isIsolatedDir(dir)))
            return {};
        const api = this.options.platform === "win32" ? path.win32 : path.posix;
        return agyIsolationEnv(api.dirname(dir), dir, this.options.env, this.options.platform);
    }
    session(id, cwd, settings, dir = this.options.dir, isWorker = false, builtIn, accountId) {
        return {
            id,
            dir,
            ...(builtIn !== undefined ? { builtIn } : {}),
            ...(accountId ? { accountId } : {}),
            cwd,
            settings,
            isWorker,
            at: Date.now(),
            title: "",
            tails: [],
            allowed: new Set(),
            version: 0,
            count: 0,
        };
    }
    async connect(session, resume) {
        if (session.acp)
            return session.acp;
        return await this.withConnectingDir(session.dir, async () => {
            await session.closing;
            if (session.acp)
                return session.acp;
            if (!this.enabled || this.disposed)
                throw new AgyError("cli_missing", "请安装或更新到 Antigravity CLI 1.5.15 以上");
            const isolated = this.isIsolatedTarget(session.dir, session);
            const verifyDirNow = async () => {
                if (!this.options.verifyIsolatedDir)
                    return undefined;
                try {
                    const id = await this.options.verifyIsolatedDir(session.dir, session.accountId);
                    return id ?? undefined;
                }
                catch (error) {
                    if (error instanceof AgyError)
                        throw error;
                    const code = error instanceof AccountConfigError ? error.code : "conflict";
                    throw new AgyError(code, error instanceof Error ? error.message : "账号目录无效或发生冲突");
                }
            };
            let initialIdentity;
            if (isolated) {
                initialIdentity = await verifyDirNow();
                const token = await readAgyTokenFile(initialIdentity?.effectiveReal ?? session.dir, this.options.env, this.options.platform);
                if (!token)
                    throw new AgyError("invalid", "请先在该电脑登录该 Antigravity 账号");
            }
            const pendingId = session.id || randomUUID();
            const [executable, proxy, teamEnv] = await Promise.all([
                this.options.executable(),
                this.proxyEnvironment(),
                this.options.teamEnv ? this.options.teamEnv(pendingId, session.isWorker).catch(() => ({})) : Promise.resolve({}),
            ]);
            if (this.disposed)
                throw new AgyError("paused", "本机控制已暂停");
            let launchDir = session.dir;
            if (isolated) {
                const finalIdentity = await verifyDirNow();
                if ((initialIdentity || finalIdentity) && !sameAgyDirIdentity(initialIdentity, finalIdentity)) {
                    throw new AgyError("conflict", "账号目录发生变更，请重试");
                }
                launchDir = finalIdentity?.effectiveReal ?? initialIdentity?.effectiveReal ?? session.dir;
                const finalToken = await readAgyTokenFile(launchDir, this.options.env, this.options.platform);
                if (!finalToken)
                    throw new AgyError("invalid", "请先在该电脑登录该 Antigravity 账号");
            }
            if (this.disposed)
                throw new AgyError("paused", "本机控制已暂停");
            // The first command notification may share a read with the session/new reply.
            let initialCommands;
            let acp;
            try {
                acp = new AgyAcp(executable, session.cwd, this.isolatedBaseEnv(launchDir, { ...proxy, ...this.profileEnv(launchDir, isolated), ...teamEnv }, isolated), (method, params, request) => {
                    if (!session.id && request === undefined && method === "session/update" && agyRecord(params.update).sessionUpdate === "available_commands_update") {
                        initialCommands = params;
                    }
                    else
                        this.onRpc(session, acp, method, params, request);
                }, () => this.disconnected(session, acp), this.profileArgs(launchDir, isolated));
            }
            catch (error) {
                throw operationError(error);
            }
            this.processes.add(acp);
            if (acp.pid)
                this.options.onProcessSpawned?.(acp.pid);
            session.acp = acp;
            const abortIfDisposed = () => {
                if (!this.disposed)
                    return;
                this.processes.delete(acp);
                if (session.acp === acp)
                    session.acp = undefined;
                void acp.close().finally(() => {
                    if (acp.pid)
                        this.options.onProcessExited?.(acp.pid);
                }).catch(() => { });
                throw new AgyError("paused", "本机控制已暂停");
            };
            try {
                await acp.initialize();
                abortIfDisposed();
                const base = { cwd: session.cwd, mcpServers: [] };
                const native = agyRecord(acp.capabilities.sessionCapabilities);
                const method = resume && native.resume && typeof native.resume === "object" ? "session/resume" : "session/load";
                if (resume && method === "session/load" && acp.capabilities.loadSession !== true) {
                    throw new AgyError("invalid", "此 Antigravity CLI 版本无法续接会话");
                }
                if (!resume && !session.isWorker) {
                    const prompt = sessionInstruction(this.options.teamConfig?.().dispatchMode ?? "prompt");
                    if (prompt)
                        base._meta = { antigravity: { systemPrompt: { append: prompt } } };
                }
                const response = resume
                    ? await acp.request(method, { ...base, sessionId: session.id }, AGY_SESSION_OPEN_MS)
                    : await acp.request("session/new", base, AGY_SESSION_OPEN_MS);
                abortIfDisposed();
                if (!resume) {
                    if (!isAgyId(response.sessionId))
                        throw new AgyError("invalid", "Antigravity CLI 返回了无效会话");
                    session.id = response.sessionId;
                    if (initialCommands)
                        this.onRpc(session, acp, "session/update", initialCommands, undefined);
                    initialCommands = undefined;
                    if (pendingId !== session.id)
                        this.options.onTeamBound?.(pendingId, session.id);
                }
                await this.configure(session, acp, session.settings, response, !resume);
                abortIfDisposed();
                return acp;
            }
            catch (error) {
                await this.retire(session);
                throw operationError(error);
            }
        });
    }
    async configure(session, acp, settings, initial, newSession = false) {
        let response = initial ?? {};
        // Antigravity's own modes: `auto_edit` lets file edits through; asking and full access both run `default`, and
        // full access is answered by this executor (see `answer`). `auto_edit` goes in as the assistants' driver sets it.
        const wanted = settings.permissions === "edits" ? "auto_edit" : "default";
        if (newSession || settings.permissions === "ask" || settings.permissions === "edits") {
            const mode = chosenConfig(response, "mode", "mode");
            const current = agyString(mode.currentValue ?? agyRecord(response.modes).currentModeId);
            if ((!initial || current) && current !== wanted) {
                const configured = wanted === "default"
                    ? await acp.request("session/set_mode", { sessionId: session.id, modeId: "default" })
                    : await acp.request("session/set_config_option", { sessionId: session.id, configId: agyString(mode.id) || "mode", value: wanted });
                response = { ...response, ...configured };
            }
        }
        if (settings.permissions)
            session.settings.permissions = settings.permissions;
        for (const [kind, configId] of [["model", "model"], ["effort", "thought_level"]]) {
            const value = settings[kind];
            if (!value)
                continue;
            const option = chosenConfig(response, configId, configId);
            let desired = value;
            if (kind === "effort") {
                if (Array.isArray(response.configOptions) && !agyString(option.id)) {
                    delete session.settings.effort;
                    continue;
                }
                if (Array.isArray(option.options)) {
                    const allowed = agyOptionValues(option.options).filter((level) => isCliEffort("agy", level));
                    if (!allowed.length) {
                        delete session.settings.effort;
                        continue;
                    }
                    const resolved = resolveCliEffort("agy", allowed, value);
                    if (!resolved) {
                        delete session.settings.effort;
                        continue;
                    }
                    desired = resolved;
                }
            }
            if (option.currentValue !== desired) {
                const configured = await acp.request("session/set_config_option", { sessionId: session.id, configId: agyString(option.id) || configId, value: desired });
                response = { ...response, ...configured };
            }
            session.settings[kind] = desired;
            if (kind === "model")
                session.model = nativeModel(response) ?? desired;
        }
        session.model = nativeModel(response) ?? session.model;
    }
    disconnected(session, acp) {
        if (session.acp !== acp)
            return;
        session.acp = undefined;
        session.commands = undefined;
        clearTimeout(session.idle);
        for (const request of this.requests.values())
            if (request.session === session)
                this.finishRequest(request, "gone");
        if (session.active) {
            session.active.error = "Antigravity CLI 已断开，当前轮结果未知";
            this.endTurn(session, session.active);
        }
        // Leave the process classified as ours until the child group is gone.
        const closing = Promise.resolve().then(() => acp.close());
        session.closing = closing;
        void closing.then(() => {
            this.processes.delete(acp);
            if (acp.pid)
                this.options.onProcessExited?.(acp.pid);
            if (session.closing === closing)
                session.closing = undefined;
        }, () => { });
    }
    async retire(session) {
        const acp = session.acp;
        if (acp)
            await acp.close();
        await session.closing;
    }
    armIdle(session) {
        clearTimeout(session.idle);
        if (!session.acp || this.disposed)
            return;
        session.idle = setTimeout(() => {
            // a turn still running when the timer fires: look again after another idle period
            if (session.active)
                return this.armIdle(session);
            void this.retire(session).then(() => {
                if (!session.active && !session.acp) {
                    session.tails = session.tails.filter((turn) => !turn.completed || Boolean(turn.error));
                }
                if (!session.isWorker && !session.active && !session.acp && session.count === 0 && !this.native.get(session.id)?.row.transcript) {
                    this.sessions.delete(session.id);
                    this.options.changed();
                }
            }).catch(() => { });
        }, session.isWorker ? AGY_WORKER_IDLE_MS : IDLE_MS);
        session.idle.unref();
    }
    async send(id, text, steer = false, replacement) {
        const session = this.sessions.get(id);
        if (!session)
            throw new AgyError("stopped", "请先继续此 Antigravity CLI 会话");
        let turn = session.active;
        if (steer && (!turn || turn.stopping))
            throw new AgyError("turn_changed", "目标轮次已经结束");
        if (replacement && (steer || !turn || turn.stopping || !session.acp))
            throw new AgyError("turn_changed", "目标轮次已经结束");
        if (!steer && !replacement && turn)
            throw new AgyError("busy", "当前轮次还在运行");
        const acp = await this.connect(session, true);
        const content = await promptContent(text, this.options.origin(), agyRecord(acp.capabilities.promptCapabilities).image === true);
        if (steer && session.active !== turn)
            throw new AgyError("turn_changed", "目标轮次已经结束");
        const bound = () => this.sessions.get(id) === session && session.acp === acp && replacement?.current();
        if (replacement) {
            if (!bound() || !turn || session.active !== turn || turn.stopping)
                throw new AgyError("turn_changed", "目标轮次已经结束");
            await replacement.interrupt();
            if (!bound() || !turn.cancelled || turn.error || session.active)
                throw new AgyError("turn_changed", "目标轮次已经结束");
            turn = undefined;
        }
        clearTimeout(session.idle);
        if (!turn) {
            const baseUnit = (await agyLastStep(session.dir, id)) ?? -1;
            if (replacement && !bound())
                throw new AgyError("turn_changed", "目标轮次已经结束");
            if (session.active)
                throw new AgyError("busy", "当前轮次还在运行");
            turn = { baseUnit, nextSlot: 0, startedAt: Date.now(), waiting: 0, stopping: false, completed: false, version: 0, items: [], calls: new Map() };
            session.active = turn;
            session.tails.push(turn);
            if (session.tails.length > MAX_RECENT_TURNS)
                session.tails.shift();
            session.count += 1;
        }
        const active = turn;
        const turnNumber = session.count;
        const ts = Date.now();
        session.title ||= clipUnits(revisedUserText(content.text).trim().split("\n", 1)[0], CLI_LIMITS.title);
        session.at = ts;
        active.lastText = undefined;
        active.items.push({ ...buildUserItem({ id: randomUUID(), ts, text: content.text }), seq: allocateOverlaySeq(active, session.tails) });
        active.version++;
        active.waiting++;
        const call = acp.prompt({ sessionId: id, prompt: content.prompt });
        void call.result.then((result) => this.promptSettled(session, active, result), (error) => this.promptSettled(session, active, {}, error));
        this.options.changed();
        try {
            await call.written;
        }
        catch {
            throw new AgyError("unknown", "写入 Antigravity CLI 的结果未知");
        }
        return { turn: turnNumber, started: !steer };
    }
    async interrupt(id) {
        const session = this.sessions.get(id);
        const turn = session?.active;
        if (!session?.acp || !turn)
            throw new AgyError("turn_changed", "目标轮次已经结束");
        turn.stopping = true;
        try {
            await session.acp.cancel(id);
        }
        catch {
            throw new AgyError("unknown", "Antigravity CLI 停止结果未知");
        }
        for (const request of this.requests.values())
            if (request.session === session)
                this.finishRequest(request, "gone", request.cancel);
        if (session.active === turn && !turn.cancelTimer) {
            turn.cancelTimer = setTimeout(() => {
                if (session.active === turn)
                    void this.retire(session).catch(() => { });
            }, CANCEL_GRACE_MS);
            turn.cancelTimer.unref();
        }
        return { outcome: "sent" };
    }
    async answer(args) {
        const request = this.requests.get(args.id);
        if (!request)
            throw new AgyError("not_found", "此请求已关闭");
        const result = request.answer(args);
        this.finishRequest(request, "nexbot");
        const outcomes = await Promise.allSettled(request.replies.map((reply) => reply(result)));
        if (!outcomes.some((outcome) => outcome.status === "fulfilled")) {
            throw new AgyError("unknown", "Antigravity CLI 未确认答复");
        }
        return { outcome: "delivered" };
    }
    promptSettled(session, turn, response, error) {
        if (session.active !== turn)
            return;
        turn.waiting--;
        if (error)
            turn.error = safeError(error);
        if (response.stopReason === "cancelled") {
            turn.stopping = true;
            turn.cancelled = true;
        }
        if (turn.waiting <= 0)
            this.endTurn(session, turn);
    }
    endTurn(session, turn) {
        if (session.active !== turn)
            return;
        clearTimeout(turn.cancelTimer);
        for (const request of this.requests.values())
            if (request.session === session)
                this.finishRequest(request, "gone");
        if (turn.error) {
            turn.items.push({ ...buildNoticeItem({ id: randomUUID(), ts: Date.now(), level: "error", text: turn.error }), seq: allocateOverlaySeq(turn, session.tails) });
        }
        else if (turn.stopping) {
            turn.items.push({ kind: "turn", id: randomUUID(), ts: Date.now(), phase: "aborted", seq: allocateOverlaySeq(turn, session.tails) });
        }
        for (const tool of turn.calls.values())
            if (tool.status === "running")
                tool.status = turn.stopping || turn.error ? "error" : "ok";
        turn.version++;
        turn.completed = true;
        turn.endedAt = Date.now();
        session.active = undefined;
        session.at = turn.endedAt;
        this.armIdle(session);
        this.options.changed();
        this.options.ended(session.id, session.count, turn.stopping ? "interrupted" : turn.error ? "error" : "end", turn.error);
    }
    onRpc(session, acp, method, params, rpcId) {
        if (session.acp !== acp || params.sessionId !== session.id || !session.id || this.disposed) {
            if (rpcId !== undefined)
                void acp.refuse(rpcId, -32602).catch(() => { });
            return;
        }
        if (method === "session/update" && rpcId === undefined) {
            this.update(session, agyRecord(params.update));
            return;
        }
        if (rpcId === undefined)
            return;
        const reply = (result) => acp.respond(rpcId, result);
        if (method === "session/request_permission")
            this.permission(session, params, reply);
        // a form is the default mode (MCP), so a request that names none is one
        else if (method === "elicitation/create" && (params.mode === undefined || params.mode === "form"))
            this.question(session, params, reply);
        else
            void acp.refuse(rpcId).catch(() => { });
    }
    update(session, update) {
        if (update.sessionUpdate === "available_commands_update") {
            const commands = new Map();
            for (const entry of agyArray(update.availableCommands)) {
                const row = agyRecord(entry);
                const name = agyString(row.name).replace(/^\//, "");
                if (name.length > 128 || !skillCommandName.test(name) || commands.has(name))
                    continue;
                commands.set(name, { name, description: clipUnits(agyString(row.description), 300) });
                if (commands.size === SKILL_LIMIT)
                    break;
            }
            session.commands = [...commands.values()];
            return;
        }
        if (update.sessionUpdate === "config_option_update" || update.sessionUpdate === "session_info_update") {
            session.model = nativeModel(update) ?? session.model;
            session.title = clipUnits(agyString(update.title), CLI_LIMITS.title) || session.title;
            this.options.changed();
        }
        const turn = session.active;
        if (!turn)
            return;
        if (update.sessionUpdate === "agent_message_chunk" || update.sessionUpdate === "agent_thought_chunk") {
            const text = agyRecord(update.content).text;
            if (typeof text !== "string" || !text)
                return;
            const kind = update.sessionUpdate === "agent_message_chunk" ? "assistant" : "thinking";
            const previous = turn.lastText;
            if (previous?.kind === kind) {
                appendItemText(previous, text);
            }
            else {
                const next = kind === "thinking"
                    ? { ...buildThinkingItem({ id: randomUUID(), ts: Date.now(), text }), seq: allocateOverlaySeq(turn, session.tails) }
                    : { ...buildAssistantItem({ id: randomUUID(), ts: Date.now(), text }), seq: allocateOverlaySeq(turn, session.tails) };
                turn.lastText = next;
                turn.items.push(next);
            }
            if (session.id) {
                this.options.onStreamChunk?.(session.id, { model: session.model, text, turnStartedAt: turn.startedAt });
            }
        }
        else if (update.sessionUpdate === "tool_call" || update.sessionUpdate === "tool_call_update") {
            const callId = agyString(update.toolCallId);
            if (!callId)
                return;
            if (session.id && turn.lastText) {
                this.options.onStreamDone?.(session.id, { model: session.model });
            }
            turn.lastText = undefined;
            let item = turn.calls.get(callId);
            if (!item) {
                item = { ...buildToolItem({ id: randomUUID(), ts: Date.now(), name: "Antigravity", status: "running" }), seq: allocateOverlaySeq(turn, session.tails) };
                turn.calls.set(callId, item);
                turn.items.push(item);
            }
            updateToolItem(item, {
                name: agyString(update.title) || undefined,
                status: update.status === "completed" ? "ok" : update.status === "failed" ? "error" : undefined,
                rawInput: update.rawInput,
                rawOutput: update.rawOutput,
            });
        }
        else
            return;
        turn.version++;
    }
    permission(session, params, reply) {
        const toolCall = agyRecord(params.toolCall);
        const toolCallId = agyString(toolCall.toolCallId);
        const opts = agyArray(params.options).map(agyRecord);
        const allow = agyString(opts.find((option) => option.kind === "allow_once")?.optionId);
        const deny = agyString(opts.find((option) => option.kind === "reject_once")?.optionId);
        const cancelled = { outcome: { outcome: "cancelled" } };
        const selected = (id) => id ? { outcome: { outcome: "selected", optionId: id } } : cancelled;
        if (session.active?.stopping) {
            void reply(cancelled).catch(() => { });
            return;
        }
        const input = toolCall.rawInput === undefined ? "" : JSON.stringify(toolCall.rawInput);
        const key = input.length > 0 && input.length <= CLI_LIMITS.requestDetail ? `${agyString(toolCall.title)}\n${input}` : "";
        const rawInput = agyRecord(toolCall.rawInput);
        const toolKind = agyString(toolCall.kind);
        const cmdLine = agyString(rawInput.CommandLine);
        const cmdShort = agyString(rawInput.command);
        const consistentCmd = !cmdLine || !cmdShort || cmdLine === cmdShort;
        const rawCmd = consistentCmd ? (cmdLine || cmdShort) : "";
        const cmdCwd = agyString(rawInput.Cwd ?? rawInput.cwd);
        const cwdAllowed = !cmdCwd || isInsideDir(session.cwd, cmdCwd, this.options.platform);
        const allowNex = (this.options.teamConfig?.().allowNexInAsk ?? true) &&
            (!toolKind || toolKind === "execute") &&
            cwdAllowed &&
            isSafeAutoApproveNexCommand(rawCmd, cmdCwd || session.cwd, this.options.platform);
        if (allow && (session.settings.permissions === "full" || allowNex || (key && session.allowed.has(key)))) {
            void reply(selected(allow)).catch(() => { });
            return;
        }
        this.openRequest(session, {
            kind: "permission", tool: "Antigravity",
            summary: truncateUtf8(agyString(toolCall.title), SUMMARY_MAX),
            detail: clipUnits(input, CLI_LIMITS.requestDetail),
            ...(key && allow ? { always: true } : {}),
        }, reply, cancelled, (args) => {
            if (args.always && args.decision === "allow" && key && allow && session.allowed.size < 128)
                session.allowed.add(key);
            return selected(args.decision === "allow" ? allow : deny);
        }, toolCallId ? `perm:${toolCallId}` : undefined);
    }
    question(session, params, reply) {
        const cancel = { action: "cancel" };
        const elicitationId = agyString(params.elicitationId);
        const fields = elicitationFields(params.requestedSchema, agyString(params.message));
        if (session.active?.stopping || !fields) {
            void reply(cancel).catch(() => { });
            return;
        }
        this.openRequest(session, {
            kind: "question", tool: "Antigravity",
            summary: truncateUtf8(agyString(params.message) || fields[0].label, SUMMARY_MAX),
            questions: elicitationQuestions(fields),
        }, reply, cancel, (args) => {
            if (args.decision !== "allow")
                return { action: "decline" };
            try {
                return { action: "accept", content: elicitationContent(fields, args.answers, args.message) };
            }
            catch (error) {
                if (error instanceof ElicitationAnswerError)
                    throw new AgyError("invalid", error.message);
                throw error;
            }
        }, elicitationId ? `q:${elicitationId}` : undefined);
    }
    openRequest(session, fields, reply, cancel, answer, nativeKey) {
        if (nativeKey) {
            for (const existing of this.requests.values()) {
                if (existing.session === session && existing.nativeKey === nativeKey) {
                    existing.replies.push(reply);
                    return;
                }
            }
        }
        const wire = {
            ...fields, id: randomUUID(), ref: cliRef("agy", session.id), expiresAt: Date.now() + REQUEST_MS,
        };
        if (!session.active || this.requests.size >= CLI_LIMITS.requestsPerSession || !parseDeviceCliMessage({ type: "cli.request", ...wire })) {
            void reply(cancel).catch(() => { });
            return;
        }
        const timer = setTimeout(() => this.finishRequest(request, "timeout", cancel), REQUEST_MS);
        timer.unref();
        const request = { wire, timer, session, nativeKey, cancel, replies: [reply], answer };
        this.requests.set(wire.id, request);
        this.options.changed();
        this.options.emit({ type: "cli.request", ...wire });
    }
    finishRequest(request, resolvedBy, respond) {
        if (!this.requests.delete(request.wire.id))
            return;
        clearTimeout(request.timer);
        if (respond !== undefined) {
            for (const reply of request.replies)
                void reply(respond).catch(() => { });
        }
        this.options.emit({ type: "cli.request.resolved", id: request.wire.id, by: resolvedBy });
        this.options.changed();
    }
    /** A watch polls only the open session. ACP items cover the gap before AGY exports native steps. */
    async marker(id) {
        const file = await agyTranscript(this.sessionDir(id), id);
        const info = file ? await stat(file).catch(() => null) : null;
        const tail = this.sessions.get(id)?.tails ?? [];
        return `${file}:${info?.size ?? 0}:${info?.mtimeMs ?? 0}:${tail.map((turn) => `${turn.startedAt}:${turn.version}`).join(",")}`;
    }
    /** Keep the line and native-id index only for the lifetime of the watch/read.
     * An ACP text delta must not rescan the entire exported history. */
    openHistory(id) {
        let current;
        let closed = false;
        return {
            close: () => { closed = true; current?.reader.close(); current = undefined; },
            page: async (options) => {
                const file = await agyTranscript(this.sessionDir(id), id);
                const info = file ? await stat(file).catch(() => undefined) : undefined;
                if (closed)
                    return { items: [], more: false };
                if (current && (!info || file !== current.path || info.ino !== current.ino || info.size < current.size ||
                    (info.size === current.size && info.mtimeMs !== current.mtimeMs))) {
                    current.reader.close();
                    current = undefined;
                }
                if (info) {
                    const reader = current?.reader ?? new TranscriptReader({ path: file, engine: "agy", watch: false });
                    current = { path: file, ino: info.ino, size: info.size, mtimeMs: info.mtimeMs, reader };
                }
                const reader = current?.reader;
                return overlayPage(async (query) => await reader?.page(query) ?? { items: [], more: false }, async () => await agyLastStep(this.sessionDir(id), id) ?? -1, this.sessions.get(id), options);
            },
        };
    }
    async page(id, options = {}, limit = options.limit ?? 40) {
        const history = this.openHistory(id);
        try {
            return await history.page({ ...options, limit });
        }
        finally {
            history.close();
        }
    }
}
