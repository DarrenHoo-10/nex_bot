import { CLI_IMAGE_PREFIX } from "../../../shared/cli-images.ts";
import { publicCliItem } from "../model-errors.ts";
import { isSwitchSignal, publicFailureText } from "../../../shared/public-errors.ts";
// HTTP surface of Agent mode. index.ts has already authenticated the caller
// and handed over the parsed body; this returns a status and a JSON body so
// index.ts writes the response the way it does for every other route.
//
// Errors are `{error, code}` with a 4xx status only: a 5xx from Core would be
// rewritten by proxies in front of it and lose the code.
import { CLI_ATTACH_MAX_BYTES, CLI_PERMISSION_MODES, cliPermissionModes, CLI_ATTACH_NAME_MAX, CLI_ERROR_TEXT, CLI_LIMITS, CLI_SEARCH, CLI_WORKTREE_NAME_MAX, MAX_SEND_TEXT, isAbsoluteCwd, isCliAccountId, isCliBranchName, isCliDeviceId, isCliEffort, isCliEngine, isCliModel, parseClaudeSettings, parseCliPasteRanges, parseCliAccountUpsertInput, parseCliAuthStartInput, parseCliAuthSubmitInput, parseCliKey, parseCliForkPoint, parseCliNoteContext, randomWorktreeName, utf8ByteLength, } from "../../../shared/cli-agents.ts";
import { createHash, randomUUID } from "node:crypto";
import { forkToTopic } from "./fork.ts";
import { CliOpError } from "./hub.ts";
import { CliFiles } from "./files.ts";
import { parseSettings } from "./supervisor.ts";
import { MAX_TRANSLATION_SOURCE, CliTranslation, isAutoTranslationEnabled } from "./translation.ts";
import { CliDispatchDefaultsStore } from "./dispatch-defaults.ts";
import { CliWorktreeAliasStore } from "./worktree-aliases.ts";
import { resolveOwnerNexIdentity, } from "./tokendance-client.ts";
import { readBoard } from "./board.ts";
import { readTimeline, timelineRange } from "./timeline.ts";
const STATUS = { invalid: 400, cwd_missing: 400, too_large: 413, not_found: 404 };
const MAX_ERROR_TEXT = 200;
const MAX_NOTE_QUOTE = 8000;
const MAX_NOTE_BODY = 4000;
/** `message` is the device's own wording (already cleaned by the hub); without it the code's standard text is used. */
export function cliErrorResult(code, message) {
    const own = typeof message === "string" ? message.trim().slice(0, MAX_ERROR_TEXT) : "";
    // CliOpError's default message is the code itself, which says nothing more than the code
    const error = code === "busy" && isSwitchSignal(own) ? own : publicFailureText(own, CLI_ERROR_TEXT[code]);
    return { status: STATUS[code] ?? 409, body: { error, code } };
}
/** Reads the raw body of an attachment upload, at most `maxBytes`;
 * null when it is larger (a declared Content-Length is refused before reading). */
export async function readCliAttachment(body, contentLength, maxBytes = CLI_ATTACH_MAX_BYTES) {
    const declared = contentLength === undefined ? NaN : Number(contentLength);
    if (Number.isFinite(declared) && declared > maxBytes)
        return null;
    const chunks = [];
    let size = 0;
    for await (const chunk of body) {
        const buffer = typeof chunk === "string" ? Buffer.from(chunk) : Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
        size += buffer.length;
        if (size > maxBytes)
            return null;
        chunks.push(buffer);
    }
    return Buffer.concat(chunks);
}
export class CliAgentRoutes {
    hub;
    store;
    extras;
    translation;
    dispatchDefaults;
    worktreeAliases;
    shortSegIds = new Map();
    /** the file viewer and page previews; index.ts serves their raw bytes */
    files;
    constructor(hub, store, extras = {}) {
        this.hub = hub;
        this.store = store;
        this.extras = extras;
        this.translation = new CliTranslation(store);
        this.dispatchDefaults = new CliDispatchDefaultsStore(store);
        this.worktreeAliases = new CliWorktreeAliasStore(store);
        this.files = new CliFiles(hub, store, Date.now, extras.hostDeviceId);
    }
    /** Null when the path is not an Agent mode route. */
    async handle(request) {
        const { method, pathname } = request;
        if (!pathname.startsWith("/api/cli-agents"))
            return null;
        const get = method === "GET", post = method === "POST", put = method === "PUT";
        const teamPost = post ? parseTeamPostRoute(pathname) : null;
        if (!(get && GET_ROUTES.has(pathname))
            && !(post && (POST_ROUTES.has(pathname) || teamPost !== null))
            && !(put && PUT_ROUTES.has(pathname)))
            return null;
        if (!request.owner)
            return { status: 403, body: { error: "此账号没有使用 Agent 会话的权限" } };
        try {
            if (get) {
                switch (pathname) {
                    case "/api/cli-agents/auto-approval": return this.extras.autoApproval ? { status: 200, body: this.extras.autoApproval.settings() } : cliErrorResult("not_found");
                    case "/api/cli-agents/auto-approval/history": return this.extras.autoApproval ? { status: 200, body: this.extras.autoApproval.history() } : cliErrorResult("not_found");
                    case "/api/cli-agents/summary-settings": return { status: 200, body: this.hub.summaries.settings() };
                    case "/api/cli-agents/session-summary": {
                        const key = request.search.get("key") ?? "";
                        if (!this.hub.session(key))
                            return cliErrorResult("not_found");
                        return { status: 200, body: this.hub.summaries.detail(key) };
                    }
                    case "/api/cli-agents/translation-settings": return { status: 200, body: this.translation.settings() };
                    case "/api/cli-agents/next-step/settings": return { status: 200, body: this.extras.nextStep?.settings() ?? { enabled: false } };
                    case "/api/cli-agents/items": return await this.items(request);
                    case "/api/cli-agents/requests": return this.requests(request);
                    case "/api/cli-agents/queue": return this.queue(request);
                    case "/api/cli-agents/send-receipt": {
                        const key = this.key(request.search.get("key"));
                        const requestId = request.search.get("requestId");
                        const clientMessageId = request.search.get("clientMessageId");
                        if (!key || !requestId || requestId.length > 128 || !clientMessageId || clientMessageId.length > 128)
                            return cliErrorResult("invalid");
                        const receipt = this.extras.workbench?.sendReceipt(key, requestId, clientMessageId);
                        return receipt ? { status: 200, body: receipt } : cliErrorResult("not_found");
                    }
                    case "/api/cli-agents/supervision": return this.supervision();
                    case "/api/cli-agents/pause": return { status: 200, body: { paused: this.hub.automationPaused() } };
                    case "/api/cli-agents/board": return {
                        status: 200,
                        body: readBoard(this.store, Date.now(), { hub: this.hub, attention: this.extras.attention }),
                    };
                    case "/api/cli-agents/teams": return this.teamsList(request);
                    case "/api/cli-agents/team-settings": return this.teamSettings();
                    case "/api/cli-agents/dispatch-defaults": return { status: 200, body: this.dispatchDefaults.get() };
                    case "/api/cli-agents/sessions/git": return await this.gitInfo(request);
                    case "/api/cli-agents/file": return await this.fileView(request);
                    case "/api/cli-agents/notes": return this.notes(request);
                    case "/api/cli-agents/search": return await this.search(request);
                    case "/api/cli-agents/skills": return await this.skills(request);
                    case "/api/cli-agents/models": return await this.models(request);
                    case "/api/cli-agents/accounts": return this.listAccounts(request);
                    case "/api/cli-agents/auth/flow": return this.getAuthFlow(request);
                    case "/api/cli-agents/dirs": return await this.dirs(request);
                    case "/api/cli-agents/branches": return await this.branches(request);
                    case "/api/cli-agents/worktrees": return this.listWorktrees(request);
                    case "/api/cli-agents/timeline": {
                        const range = timelineRange(request.search);
                        if (!range)
                            return { status: 400, body: { error: "时间范围无效" } };
                        return { status: 200, body: readTimeline(this.hub, range.from, range.to) };
                    }
                    case "/api/cli-agents/stats/overview": return await this.statsOverview(request);
                    case "/api/cli-agents/stats/models": return await this.statsModels(request);
                    case "/api/cli-agents/stats/skills": return await this.statsSkills(request);
                    case "/api/cli-agents/stats/quotas": return await this.statsQuotas(request);
                    case "/api/cli-agents/stats/activity": return await this.statsActivity(request);
                    default: return {
                        status: 200,
                        body: {
                            ...this.hub.list(),
                            paused: this.hub.automationPaused(),
                            requests: this.hub.requests(),
                            ...(this.extras.workbench ? { workbench: this.extras.workbench.list(), deletedKeys: this.extras.workbench.deletedKeys(), queues: this.extras.workbench.queues() } : {}),
                            ...(this.extras.teams ? { teams: this.extras.teams.listRuns() } : {}),
                        },
                    };
                }
            }
            const data = request.data ?? {};
            if (put) {
                if (pathname === "/api/cli-agents/auto-approval")
                    return this.extras.autoApproval?.save(data) ?? cliErrorResult("not_found");
                if (pathname === "/api/cli-agents/summary-settings")
                    return this.hub.summaries.saveSettings(data);
                if (pathname === "/api/cli-agents/next-step/settings") {
                    if (!this.extras.nextStep)
                        return cliErrorResult("not_found");
                    if (typeof data.enabled !== "boolean")
                        return cliErrorResult("invalid");
                    return { status: 200, body: this.extras.nextStep.saveSettings(data.enabled) };
                }
                if (pathname === "/api/cli-agents/team-settings")
                    return this.putTeamSettings(data);
                if (pathname === "/api/cli-agents/dispatch-defaults")
                    return this.putDispatchDefaults(data);
                if (pathname === "/api/cli-agents/pause")
                    return this.putPause(request, data);
                return this.putSupervision(request, data);
            }
            if (teamPost)
                return await this.handleTeamPost(request, teamPost);
            switch (pathname) {
                case "/api/cli-agents/translation-settings": return { status: 200, body: this.translation.saveSettings(data) };
                case "/api/cli-agents/translate": return await this.translate(data);
                case "/api/cli-agents/start": return await this.start(request, data);
                case "/api/cli-agents/continue": return await this.continueSession(request, data);
                case "/api/cli-agents/regenerate":
                    // Old Core must reject this request instead of delivering it as an ordinary send.
                    if (!this.extras.workbench || data.delivery !== "send" || !data.revisesMessageId)
                        return cliErrorResult("invalid");
                    return await this.send(request, data, undefined, true);
                case "/api/cli-agents/send": return await this.send(request, data);
                case "/api/cli-agents/compact": return this.compact(request, data);
                case "/api/cli-agents/steer-waiting": return await this.steerWaiting(request, data);
                case "/api/cli-agents/interrupt": return await this.interrupt(request, data);
                case "/api/cli-agents/probe": {
                    if (!isCliDeviceId(data.deviceId))
                        return cliErrorResult("invalid");
                    return { status: 200, body: { device: await this.hub.probe(request.sessionId, data.deviceId) } };
                }
                case "/api/cli-agents/open-local": return { status: 410, body: { error: "「在电脑上打开」已下线，请使用远程终端并更新客户端", code: "unsupported" } };
                case "/api/cli-agents/answer": return await this.answer(request, data);
                case "/api/cli-agents/fork": return await this.fork(request, data);
                case "/api/cli-agents/file/site": return await this.fileSite(request, data);
                case "/api/cli-agents/fork-message": return await this.fork(request, data, true);
                case "/api/cli-agents/queue/edit": return await this.queueEdit(data);
                case "/api/cli-agents/queue/withdraw": return await this.queueWithdraw(data);
                case "/api/cli-agents/queue/steer": return await this.queueSteer(data);
                case "/api/cli-agents/queue/resume": return await this.queueResume(request, data);
                case "/api/cli-agents/sessions/branch": return await this.branchSession(request, data);
                case "/api/cli-agents/sessions/reorder": return this.reorderSessions(data);
                case "/api/cli-agents/sessions/rename": return await this.sessionUpdate(request, data, "rename");
                case "/api/cli-agents/sessions/archive": return await this.sessionUpdate(request, data, "archive");
                case "/api/cli-agents/sessions/restore": return await this.sessionUpdate(request, data, "restore");
                case "/api/cli-agents/sessions/delete": return await this.sessionUpdate(request, data, "delete");
                case "/api/cli-agents/sessions/switch-account": return await this.switchAccount(request, data);
                case "/api/cli-agents/sessions/materialize-handoff": return await this.materializeHandoff(request, data);
                case "/api/cli-agents/accounts/upsert": return await this.upsertAccount(request, data);
                case "/api/cli-agents/accounts/remove": return await this.removeAccount(request, data);
                case "/api/cli-agents/accounts/default": return await this.setDefaultAccount(request, data);
                case "/api/cli-agents/accounts/probe": return await this.probeAccounts(request, data);
                case "/api/cli-agents/harnesses/status": return await this.harnessStatus(request, data);
                case "/api/cli-agents/harnesses/install": return await this.installHarness(request, data);
                case "/api/cli-agents/harnesses/upgrade": return await this.upgradeHarness(request, data);
                case "/api/cli-agents/auth/start": return await this.authStart(request, data);
                case "/api/cli-agents/auth/submit": return await this.authSubmit(request, data);
                case "/api/cli-agents/auth/cancel": return await this.authCancel(request, data);
                case "/api/cli-agents/notes": return this.createNote(request, data);
                case "/api/cli-agents/notes/update": return this.updateNote(data);
                case "/api/cli-agents/notes/delete": return this.deleteNote(data);
                case "/api/cli-agents/worktrees": return this.saveWorktree(request, data);
                case "/api/cli-agents/worktrees/rename": return this.renameWorktree(request, data);
                case "/api/cli-agents/worktrees/delete": return this.deleteWorktree(request, data);
                case "/api/cli-agents/uploads/prepare":
                case "/api/cli-agents/uploads/complete": {
                    const key = this.key(data.key);
                    if (!key)
                        return cliErrorResult("invalid");
                    const session = this.hub.session(key);
                    if (!session)
                        return cliErrorResult("not_found");
                    const direct = this.extras.images?.direct;
                    if (pathname.endsWith("/prepare")) {
                        if (data.kind === "attach") {
                            if (!session.online)
                                throw new CliOpError("device_offline");
                            this.hub.requireFeature(session.deviceId, "attach");
                        }
                        return { status: 200, body: direct?.prepare(request.sessionId, key, data) ?? { mode: "core" } };
                    }
                    if (!direct || !request.imageOrigin)
                        return cliErrorResult("invalid");
                    const result = await direct.complete(request.sessionId, key, session.deviceId, request.imageOrigin, data);
                    if (result.kind === "images")
                        return { status: 200, body: { path: CLI_IMAGE_PREFIX + result.fileId } };
                    if (!this.hub.session(key)?.online)
                        throw new CliOpError("device_offline");
                    this.hub.requireFeature(session.deviceId, "attach");
                    const payload = this.hub.hasFeature(session.deviceId, "ossAttach") ? direct.download(result.file) : await direct.read(result.file);
                    this.store.audit("cli.attach", "cli_session", key, { sessionId: request.sessionId, size: result.file.size });
                    return { status: 200, body: await this.hub.attach(request.sessionId, key, result.name, payload) };
                }
                case "/api/cli-agents/attach": return await this.attach(request);
                case "/api/cli-agents/images": return await this.uploadImage(request);
                case "/api/cli-agents/seen": return this.seen(data);
                case "/api/cli-agents/draft": return this.draft(data);
                default: return this.hide(data);
            }
        }
        catch (error) {
            if (error instanceof CliOpError)
                return cliErrorResult(error.code, error.message);
            throw error;
        }
    }
    /** The outbox of one logical session, by native key or logical id. */
    queue(request) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const key = request.search.get("key");
        if (!key)
            return cliErrorResult("invalid");
        try {
            return { status: 200, body: { queue: workbench.queueForWorkbench(String(workbench.resolve(key).id)) } };
        }
        catch (error) {
            if (error instanceof CliOpError)
                return cliErrorResult(error.code, error.message);
            throw error;
        }
    }
    compact(request, data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const key = this.key(data.key);
        const { requestId, instructions, retryEntryId, expectedVersion } = data;
        if (!key || typeof requestId !== "string" || !requestId || requestId.length > 128)
            return cliErrorResult("invalid");
        if (instructions !== undefined && typeof instructions !== "string")
            return cliErrorResult("invalid");
        const retry = this.entryInput({ entryId: retryEntryId, expectedVersion });
        if ((retryEntryId !== undefined || expectedVersion !== undefined) && (!retry || instructions !== undefined))
            return cliErrorResult("invalid");
        const queue = workbench.compact(key, requestId, instructions, retry ?? undefined);
        this.store.audit("cli.compact", "cli_session", key, { sessionId: request.sessionId, retry: !!retry });
        return { status: 200, body: { queue } };
    }
    queueEdit(data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const input = this.entryInput(data);
        const text = data.text;
        if (!input || typeof text !== "string" || text.length < 1)
            return cliErrorResult("invalid");
        if (text.length > MAX_SEND_TEXT || utf8ByteLength(text) > MAX_SEND_TEXT)
            return cliErrorResult("too_large");
        return { status: 200, body: { entry: workbench.editEntry(input, text) } };
    }
    queueWithdraw(data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const input = this.entryInput(data);
        if (!input)
            return cliErrorResult("invalid");
        return { status: 200, body: { entry: workbench.withdrawEntry(input) } };
    }
    async queueSteer(data, waitingSteer) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const input = this.entryInput(data);
        if (!input)
            return cliErrorResult("invalid");
        const expectedTurnId = typeof data.expectedTurnId === "string" ? data.expectedTurnId : undefined;
        const entry = await workbench.steerEntry(input, expectedTurnId, waitingSteer);
        return { status: 200, body: { entry } };
    }
    async queueResume(request, data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const key = this.key(data.key) ?? this.workbenchRef(data);
        if (!key)
            return cliErrorResult("invalid");
        this.store.audit("cli.queue_resume", "cli_session", key, { sessionId: request.sessionId });
        workbench.resume(request.sessionId, key);
        return { status: 200, body: { ok: true } };
    }
    entryInput(data) {
        const { entryId, expectedVersion } = data;
        if (typeof entryId !== "string" || entryId.length < 1 || entryId.length > 128)
            return null;
        if (typeof expectedVersion !== "number" || !Number.isSafeInteger(expectedVersion) || expectedVersion < 0)
            return null;
        return { entryId, expectedVersion };
    }
    /** The workbench accepts a logical session id where a native key goes. */
    workbenchRef(data) {
        const id = data.id ?? data.workbenchId ?? data.parentId;
        return typeof id === "string" && id.length >= 1 && id.length <= 128 ? id : null;
    }
    async branchSession(request, data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const requestId = data.requestId;
        if (typeof requestId !== "string" || requestId.length < 1 || requestId.length > 128)
            return cliErrorResult("invalid");
        const parent = this.key(data.parentKey) ?? this.workbenchRef(data);
        if (!parent)
            return cliErrorResult("invalid");
        const title = typeof data.title === "string" ? data.title.trim().slice(0, 200) : "";
        const kind = data.kind === "side" ? "side" : "fork";
        this.store.audit("cli.branch", "cli_session", parent, { sessionId: request.sessionId, requestId });
        // the parent may come as a native key or a logical id; both resolve
        const row = workbench.branch(String(workbench.resolve(parent).id), requestId, { kind, ...(title ? { title } : {}) });
        return { status: 200, body: { id: row.id, parentId: row.parent_id, version: row.version } };
    }
    async sessionUpdate(request, data, action) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        // A logical id carries the version the client saw. A native key is enough
        // on its own: most sessions have no logical row until the first change,
        // which creates it here, so the current version is the expected one.
        const key = this.key(data.key);
        const ref = key ?? this.workbenchRef(data);
        if (!ref)
            return cliErrorResult("invalid");
        const expected = data.expectedVersion;
        if (expected !== undefined && (typeof expected !== "number" || !Number.isSafeInteger(expected) || expected < 0))
            return cliErrorResult("invalid");
        if (!key && expected === undefined)
            return cliErrorResult("invalid");
        if (action === "rename") {
            const title = data.title;
            if (typeof title !== "string" || !title.trim() || title.trim().length > 200)
                return cliErrorResult("invalid");
            const current = workbench.resolve(ref);
            const row = workbench.rename(String(current.id), title.trim(), typeof expected === "number" ? expected : Number(current.version));
            return { status: 200, body: { session: workbench.viewOf(row) } };
        }
        const initial = workbench.find(ref);
        if (!initial && !key)
            return cliErrorResult("not_found");
        const runUpdate = async () => {
            const existing = initial ? workbench.find(String(initial.id)) : workbench.find(ref);
            if (!existing && !key)
                return cliErrorResult("not_found");
            if (existing && expected !== undefined && Number(existing.version) !== expected)
                return cliErrorResult("conflict");
            const sessionKey = existing?.session_key ? String(existing.session_key) : key;
            if (!existing && sessionKey && !this.hub.session(sessionKey))
                return cliErrorResult("not_found");
            if (action === "delete") {
                const leadKeys = existing ? workbench.allSessionKeysFor(String(existing.id)) : sessionKey ? [sessionKey] : [];
                const teams = this.extras.teams;
                const workerKeys = leadKeys.flatMap(lead => teams?.workerKeysForLead(lead) ?? []);
                const remove = () => workbench.deleteWithWorkers(request.sessionId, existing, leadKeys, workerKeys);
                const body = teams ? await teams.withLeadDeletion(request.sessionId, leadKeys, remove) : await remove();
                for (const deletedKey of [...leadKeys, ...workerKeys]) {
                    if (parseCliKey(deletedKey))
                        this.extras.nextStep?.invalidate(deletedKey, true);
                }
                return { status: 200, body };
            }
            if (sessionKey) {
                this.store.audit(`cli.${action}`, "cli_session", sessionKey, { sessionId: request.sessionId });
                // Process older folded segments FIRST so if one fails, the representative key remains intact for retries.
                if (existing) {
                    for (const segKey of workbench.allSessionKeysFor(String(existing.id))) {
                        if (segKey === sessionKey)
                            continue;
                        await this.hub.archive(request.sessionId, segKey, action === "archive").catch((err) => {
                            if (err instanceof CliOpError && err.code === "not_found")
                                return;
                            throw err;
                        });
                    }
                }
                await this.hub.archive(request.sessionId, sessionKey, action === "archive");
            }
            const wantArchived = action === "archive";
            if (wantArchived && sessionKey && parseCliKey(sessionKey)) {
                this.extras.nextStep?.invalidate(sessionKey, true);
            }
            const current = existing ? (workbench.find(String(existing.id)) ?? existing) : workbench.resolve(ref);
            const updatedRow = (current.archived === 1) === wantArchived
                ? current
                : workbench.setArchived(String(current.id), wantArchived, Number(current.version));
            // Archiving or restoring a lead cascades to all its collaboration workers (design §11.2).
            if (sessionKey && this.extras.teams) {
                for (const workerKey of this.extras.teams.workerKeysForLead(sessionKey)) {
                    if (workerKey === sessionKey)
                        continue;
                    await this.hub.archive(request.sessionId, workerKey, wantArchived).catch(() => undefined);
                    const workerWb = workbench.find(workerKey);
                    if (workerWb && (workerWb.archived === 1) !== wantArchived) {
                        try {
                            workbench.setArchived(String(workerWb.id), wantArchived, Number(workerWb.version));
                        }
                        catch { /* ignore */ }
                    }
                }
            }
            return { status: 200, body: { session: workbench.viewOf(updatedRow) } };
        };
        return initial ? workbench.withLock(String(initial.id), runUpdate) : runUpdate();
    }
    /** Annotations of one conversation, by native key or logical id. */
    notes(request) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const key = request.search.get("key");
        if (!key || (!this.key(key) && key.length > 128))
            return cliErrorResult("invalid");
        return { status: 200, body: { notes: workbench.listNotes(key) } };
    }
    createNote(request, data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const ref = this.key(data.key) ?? this.workbenchRef(data);
        const { id, message, quote, body, num, start, end } = data;
        if (!ref)
            return cliErrorResult("invalid");
        if (id !== undefined && (typeof id !== "string" || id.length < 1 || id.length > 128))
            return cliErrorResult("invalid");
        if (typeof message !== "string" || message.length < 1 || message.length > 200)
            return cliErrorResult("invalid");
        if (typeof quote !== "string" || !quote.trim())
            return cliErrorResult("invalid");
        if (typeof body !== "string" || !body.trim())
            return cliErrorResult("invalid");
        if (quote.length > MAX_NOTE_QUOTE || body.length > MAX_NOTE_BODY)
            return cliErrorResult("too_large");
        const context = parseCliNoteContext(data.context);
        if (data.context !== undefined && !context)
            return cliErrorResult("invalid");
        const integer = (value, max) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0 && value <= max;
        if (num !== undefined && (!integer(num, 100_000) || num < 1))
            return cliErrorResult("invalid");
        if ((start === undefined) !== (end === undefined))
            return cliErrorResult("invalid");
        if (start !== undefined && (!integer(start, 10_000_000) || !integer(end, 10_000_000) || end <= start))
            return cliErrorResult("invalid");
        this.store.audit("cli.note_create", "cli_session", ref, { sessionId: request.sessionId, length: body.length });
        const note = workbench.createNote(ref, {
            ...(typeof id === "string" ? { id } : {}), message, quote, body, context,
            ...(typeof num === "number" ? { num } : {}),
            ...(typeof start === "number" && typeof end === "number" ? { start, end } : {}),
        });
        return { status: 200, body: { note } };
    }
    updateNote(data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const { id, expectedVersion, body } = data;
        if (typeof id !== "string" || id.length < 1 || id.length > 128)
            return cliErrorResult("invalid");
        if (typeof expectedVersion !== "number" || !Number.isSafeInteger(expectedVersion) || expectedVersion < 0)
            return cliErrorResult("invalid");
        if (typeof body !== "string" || !body.trim())
            return cliErrorResult("invalid");
        if (body.length > MAX_NOTE_BODY)
            return cliErrorResult("too_large");
        return { status: 200, body: { note: workbench.updateNote(id, expectedVersion, body) } };
    }
    deleteNote(data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const { id, expectedVersion } = data;
        if (typeof id !== "string" || id.length < 1 || id.length > 128)
            return cliErrorResult("invalid");
        if (typeof expectedVersion !== "number" || !Number.isSafeInteger(expectedVersion) || expectedVersion < 0)
            return cliErrorResult("invalid");
        workbench.deleteNote(id, expectedVersion);
        return { status: 200, body: { ok: true } };
    }
    async gitInfo(request) {
        const key = this.key(request.search.get("key"));
        if (!key)
            return cliErrorResult("invalid");
        this.store.audit("cli.git", "cli_session", key, { sessionId: request.sessionId });
        const result = await this.hub.git(request.sessionId, key);
        const parsed = parseCliKey(key);
        const session = this.hub.session(key);
        const targetPath = result.worktree ?? session?.cwd;
        const alias = parsed && targetPath ? this.worktreeAliases.findByPath(parsed.deviceId, targetPath) : null;
        return { status: 200, body: alias ? { ...result, worktreeName: alias.name } : result };
    }
    requests(request) {
        const key = request.search.get("key");
        if (key !== null && !this.key(key))
            return cliErrorResult("invalid");
        return { status: 200, body: { requests: this.hub.requests(key ?? undefined) } };
    }
    async answer(request, data) {
        const { id, decision, answers, message, always } = data;
        if (typeof id !== "string" || id.length < 1 || id.length > CLI_LIMITS.requestId)
            return cliErrorResult("invalid");
        if (decision !== "allow" && decision !== "deny" && decision !== "discuss" && decision !== "skip")
            return cliErrorResult("invalid");
        if (always !== undefined && typeof always !== "boolean")
            return cliErrorResult("invalid");
        if (message !== undefined && (typeof message !== "string" || message.length > CLI_LIMITS.answerMessage))
            return cliErrorResult("invalid");
        let chosen;
        if (answers !== undefined) {
            if (typeof answers !== "object" || answers === null || Array.isArray(answers))
                return cliErrorResult("invalid");
            const entries = Object.entries(answers);
            if (entries.length > CLI_LIMITS.requestQuestions)
                return cliErrorResult("invalid");
            chosen = {};
            for (const [question, answer] of entries) {
                if (typeof answer !== "string" || answer.length > CLI_LIMITS.requestAnswer)
                    return cliErrorResult("invalid");
                chosen[question] = answer;
            }
        }
        // Card exits are audited after validating the pending card and claiming it in the hub.
        if (decision === "allow" || decision === "deny") {
            this.store.audit("cli.answer", "cli_request", id, { sessionId: request.sessionId, decision, ...(always === true ? { always: true } : {}) });
        }
        const result = await this.hub.answer(request.sessionId, id, decision, chosen, message, always === true);
        return { status: 200, body: { outcome: result.outcome } };
    }
    teamsList(request) {
        const teams = this.extras.teams;
        if (!teams)
            return { status: 200, body: { runs: [] } };
        const lead = request.search.get("lead");
        if (lead !== null && !this.key(lead))
            return cliErrorResult("invalid");
        return { status: 200, body: { runs: teams.listRuns(lead ?? undefined) } };
    }
    teamSettings() {
        const teams = this.extras.teams;
        if (!teams)
            return cliErrorResult("not_found");
        return { status: 200, body: { settings: teams.settings() } };
    }
    putTeamSettings(data) {
        const teams = this.extras.teams;
        if (!teams)
            return cliErrorResult("not_found");
        const patch = data.settings !== undefined ? data.settings : data;
        return { status: 200, body: { settings: teams.saveSettings(patch) } };
    }
    putDispatchDefaults(data) {
        try {
            if (data.botId !== undefined) {
                if (typeof data.botId !== "string" || !data.botId.trim())
                    return cliErrorResult("invalid", "Bot ID 无效");
                if (!("config" in data))
                    return cliErrorResult("invalid", "缺少 config 参数");
                return { status: 200, body: this.dispatchDefaults.saveBot(data.botId, data.config) };
            }
            if ("global" in data) {
                return { status: 200, body: this.dispatchDefaults.saveGlobal(data.global) };
            }
            return cliErrorResult("invalid", "请提供 global 或 botId/config");
        }
        catch (error) {
            return cliErrorResult("invalid", error instanceof Error ? error.message : "保存失败");
        }
    }
    async handleTeamPost(request, route) {
        const teams = this.extras.teams;
        if (!teams)
            return cliErrorResult("not_found");
        if (route.action === "stop-worker")
            return { status: 200, body: { run: await teams.stopWorkerByUser(request.sessionId, route.runId, route.workerName) } };
        if (route.action === "retry-worker") {
            const { requestId, engine, model, effort } = request.data ?? {};
            if (typeof requestId !== "string" || !requestId.trim() || requestId.length > 128 ||
                (engine !== undefined && !isCliEngine(engine)) ||
                (model !== undefined && model !== "" && !isCliModel(model)) ||
                (effort !== undefined && (typeof effort !== "string" || effort.length > 32)))
                return cliErrorResult("invalid");
            const run = await teams.retryWorkerByUser(request.sessionId, route.runId, route.workerName, { requestId, engine, model, effort });
            return { status: 200, body: { run } };
        }
        if (route.action === "pause")
            return { status: 200, body: { run: teams.pauseRun(request.sessionId, route.runId) } };
        if (route.action === "resume")
            return { status: 200, body: { run: teams.resumeRun(request.sessionId, route.runId) } };
        return { status: 200, body: { run: await teams.cancelRun(request.sessionId, route.runId) } };
    }
    supervision() {
        const supervisor = this.extras.supervisor;
        return supervisor ? { status: 200, body: supervisor.overview() } : cliErrorResult("not_found");
    }
    putPause(request, data) {
        if (typeof data.paused !== "boolean")
            return cliErrorResult("invalid");
        const paused = this.hub.setAutomationPaused(request.sessionId, data.paused);
        return { status: 200, body: { paused } };
    }
    /** `{cwd?, settings}`: switches for one workspace folder, or for all without `cwd`. `settings: null` removes a folder's override. */
    putSupervision(request, data) {
        const supervisor = this.extras.supervisor;
        if (!supervisor)
            return cliErrorResult("not_found");
        const { cwd } = data;
        if (cwd !== undefined && !isAbsoluteCwd(cwd))
            return cliErrorResult("invalid");
        let settings;
        if (data.settings === null)
            settings = null;
        else {
            settings = parseSettings(data.settings);
            if (!settings)
                return cliErrorResult("invalid");
        }
        if (settings === null && cwd === undefined)
            return cliErrorResult("invalid");
        supervisor.put(cwd, settings, request.sessionId);
        return { status: 200, body: supervisor.overview() };
    }
    async fork(request, data, anchored = false) {
        const key = this.key(data.key);
        const { botId } = data;
        const itemId = anchored ? data.itemId : undefined;
        if (!key || typeof botId !== "string" || botId.length < 1 || botId.length > 100)
            return cliErrorResult("invalid");
        if (anchored && (typeof itemId !== "string" || itemId.length < 1 || itemId.length > 200))
            return cliErrorResult("invalid");
        const agents = this.extras.agents;
        if (!agents)
            return cliErrorResult("not_found");
        this.store.audit("cli.fork", "cli_session", key, { sessionId: request.sessionId, botId });
        try {
            const forked = await forkToTopic(this.hub, agents, request.sessionId, key, botId, typeof itemId === "string" ? itemId : undefined);
            return { status: 200, body: forked };
        }
        catch (error) {
            if (error instanceof CliOpError)
                throw error;
            // the agent module words its own refusals (unknown assistant, bad topic)
            return { status: 400, body: { error: error instanceof Error ? error.message : "无法创建话题", code: "invalid" } };
        }
    }
    key(value) {
        return typeof value === "string" && parseCliKey(value) ? value : null;
    }
    /** `GET /file?key=&path=`: a file on the session's computer for the viewer. */
    async fileView(request) {
        const key = this.key(request.search.get("key"));
        const path = request.search.get("path") ?? "";
        if (!key || !path || path.length > CLI_LIMITS.cwd)
            return cliErrorResult("invalid");
        return { status: 200, body: await this.files.view(request.sessionId, key, path) };
    }
    /** `POST /file/site {key, path}`: a sandboxed page address for an HTML file. */
    async fileSite(request, data) {
        const key = this.key(data.key);
        const path = typeof data.path === "string" ? data.path : "";
        if (!key || !path || path.length > CLI_LIMITS.cwd)
            return cliErrorResult("invalid");
        return { status: 200, body: await this.files.site(request.sessionId, key, path) };
    }
    async items(request) {
        const key = this.key(request.search.get("key"));
        if (!key)
            return cliErrorResult("invalid");
        const before = request.search.get("before") ?? undefined;
        if (before !== undefined && (before.length < 1 || before.length > 240))
            return cliErrorResult("invalid");
        const view = request.search.get("view") ?? undefined;
        if (view === "activity") {
            if (before || request.search.has("turnId"))
                return cliErrorResult("invalid");
            const activity = await this.hub.sessionActivity(request.sessionId, key);
            return { status: 200, body: { view, ...activity } };
        }
        if (view !== undefined && view !== "conversation" && view !== "detail")
            return cliErrorResult("invalid");
        const rawTurnIdParam = request.search.get("turnId") ?? undefined;
        const epoch = request.search.has("epoch") ? Number(request.search.get("epoch")) : undefined;
        if (view === "detail" && (!rawTurnIdParam || rawTurnIdParam.length > 240))
            return cliErrorResult("invalid");
        if (epoch !== undefined && (!Number.isSafeInteger(epoch) || epoch < 1))
            return cliErrorResult("invalid");
        const workbench = this.extras.workbench;
        const wb = workbench ? workbench.find(key) : undefined;
        const segments = wb ? workbench.segmentsOf(String(wb.id)) : [];
        const events = wb ? workbench.eventsOf(String(wb.id)) : [];
        let targetKey = key;
        let targetBefore = before;
        let targetTurnId = rawTurnIdParam;
        let targetEpoch = epoch;
        let currentSeq = null;
        let expectedSegEpoch;
        const resolveSegId = (rawId) => {
            const m = /^s(\d+)(?:@(\d+))?:(.+)$/.exec(rawId);
            if (!m)
                return null;
            const parsedEpoch = m[2] !== undefined ? Number(m[2]) : undefined;
            if (/^s\d+(?:@\d+)?:h:[0-9a-f]{16}$/.test(rawId)) {
                const mapped = wb ? this.shortSegIds.get(`${String(wb.id)}\0${rawId}`) : undefined;
                return mapped ? { seq: mapped.seq, ...(parsedEpoch !== undefined ? { epoch: parsedEpoch } : {}), raw: mapped.rawId } : "expired";
            }
            return { seq: Number(m[1]), ...(parsedEpoch !== undefined ? { epoch: parsedEpoch } : {}), raw: m[3] };
        };
        const segDetailRef = view === "detail" && rawTurnIdParam && segments.length > 1 ? resolveSegId(rawTurnIdParam) : null;
        if (segDetailRef === "expired") {
            return cliErrorResult("conflict", "历史消息引用已过期，请刷新会话");
        }
        if (segDetailRef) {
            const seg = segments.find((s) => s.seq === segDetailRef.seq);
            if (!seg || segDetailRef.raw.length > CLI_LIMITS.itemId)
                return cliErrorResult("invalid");
            targetKey = seg.sessionKey;
            targetTurnId = segDetailRef.raw;
            targetEpoch = segDetailRef.epoch;
            if (segDetailRef.epoch !== undefined)
                expectedSegEpoch = segDetailRef.epoch;
        }
        else if (view !== "detail" && segments.length > 1) {
            if (before && before.startsWith("seg:")) {
                const rest = before.slice(4);
                const sep = rest.indexOf(":");
                if (sep === -1)
                    return cliErrorResult("invalid");
                const seqPart = rest.slice(0, sep);
                const itemCursor = rest.slice(sep + 1);
                const atIdx = seqPart.indexOf("@");
                const seqNum = Number(atIdx >= 0 ? seqPart.slice(0, atIdx) : seqPart);
                if (atIdx >= 0) {
                    const parsedEpoch = Number(seqPart.slice(atIdx + 1));
                    if (!Number.isSafeInteger(parsedEpoch) || parsedEpoch < 1)
                        return cliErrorResult("invalid");
                    expectedSegEpoch = parsedEpoch;
                }
                const seg = segments.find((s) => s.seq === seqNum);
                if (!seg || !Number.isInteger(seqNum) || itemCursor.length > CLI_LIMITS.itemId)
                    return cliErrorResult("invalid");
                currentSeq = seg.seq;
                targetKey = seg.sessionKey;
                targetBefore = itemCursor || undefined;
            }
            else if (before && before.length > CLI_LIMITS.itemId) {
                return cliErrorResult("invalid");
            }
            else {
                // Bind raw non-`seg:` cursors on a multi-segment workbench to the latest segment so
                // reaching its oldest item still transitions seamlessly to `seg:<prevSeq>:`.
                const latest = segments[segments.length - 1];
                currentSeq = latest.seq;
                targetKey = latest.sessionKey;
            }
        }
        else if ((before && before.length > CLI_LIMITS.itemId) || (rawTurnIdParam && rawTurnIdParam.length > CLI_LIMITS.itemId)) {
            return cliErrorResult("invalid");
        }
        const page = await this.hub.items(request.sessionId, targetKey, targetBefore, { view, turnId: targetTurnId, epoch: targetEpoch });
        if (expectedSegEpoch !== undefined && page.epoch !== expectedSegEpoch) {
            return cliErrorResult("conflict", "历史记录已变化，请刷新会话");
        }
        if (view === "detail") {
            if (segDetailRef) {
                return {
                    status: 200,
                    body: {
                        ...page,
                        key,
                        turnId: rawTurnIdParam,
                        items: page.items.map((item) => ({ ...publicCliItem(item), ...(item.turnId ? { turnId: rawTurnIdParam } : {}) })),
                    },
                };
            }
            return { status: 200, body: { ...page, key, turnId: rawTurnIdParam, items: page.items.map(publicCliItem) } };
        }
        const latestSeq = segments.length > 0 ? segments[segments.length - 1].seq : null;
        const isOlderSeg = segments.length > 1 && currentSeq !== null && latestSeq !== null && currentSeq < latestSeq;
        const rawItems = [...page.items];
        const displayIdByRaw = new Map();
        const mapSegId = (rawId, includeEpoch = false) => {
            if (!isOlderSeg || currentSeq === null || !wb)
                return rawId;
            const tag = includeEpoch && page.epoch !== undefined ? `s${currentSeq}@${page.epoch}` : `s${currentSeq}`;
            const candidate = `${tag}:${rawId}`;
            if (candidate.length <= CLI_LIMITS.itemId)
                return candidate;
            const digest = createHash("sha256").update(rawId).digest("hex").slice(0, 16);
            const shortId = `${tag}:h:${digest}`;
            const mapKey = `${String(wb.id)}\0${shortId}`;
            this.shortSegIds.delete(mapKey);
            this.shortSegIds.set(mapKey, { seq: currentSeq, rawId });
            if (this.shortSegIds.size > 2000) {
                const oldest = this.shortSegIds.keys().next().value;
                if (oldest !== undefined)
                    this.shortSegIds.delete(oldest);
            }
            return shortId;
        };
        const mappedItems = isOlderSeg
            ? rawItems.map((item) => {
                const nextId = mapSegId(item.id, false);
                displayIdByRaw.set(item.id, nextId);
                return {
                    ...item,
                    id: nextId,
                    ...(item.turnId ? { turnId: mapSegId(item.turnId, true) } : {}),
                };
            })
            : rawItems;
        let items = [...mappedItems];
        let more = page.more;
        const toNotice = (ev) => ({
            kind: "notice",
            id: `evt:${ev.id}`,
            turnId: `evt:${ev.id}`,
            ts: ev.createdAt,
            level: "info",
            text: ev.transition === "handoff"
                ? (ev.pending ? `将在下一条消息切换至「${ev.accountName}」· 待交接上下文` : `已切换至「${ev.accountName}」· 已交接上下文`)
                : `已切换至「${ev.accountName}」`,
        });
        const seenEvents = new Set();
        const takeEvents = (list) => list.filter((e) => {
            if (seenEvents.has(e.id))
                return false;
            seenEvents.add(e.id);
            return true;
        });
        const interleaveForSession = (sessionKey, isLatestPage, hasNewerSegment) => {
            // Handoff events already live uniquely at the newer segment's top boundary once a newer segment exists.
            const segEvents = takeEvents(events.filter((e) => e.afterSessionKey === sessionKey && (!hasNewerSegment || e.transition === "native")));
            if (!segEvents.length)
                return;
            const tail = [];
            for (const ev of segEvents) {
                if (ev.afterTurnId && rawItems.length) {
                    let lastRawIdx = -1;
                    for (let i = rawItems.length - 1; i >= 0; i -= 1) {
                        if (rawItems[i].turnId === ev.afterTurnId || rawItems[i].id === ev.afterTurnId) {
                            lastRawIdx = i;
                            break;
                        }
                    }
                    if (lastRawIdx >= 0) {
                        const anchorDisplayId = mappedItems[lastRawIdx].id;
                        const insertAt = items.findIndex((it) => it.id === anchorDisplayId);
                        if (insertAt >= 0) {
                            items.splice(insertAt + 1, 0, toNotice(ev));
                            continue;
                        }
                    }
                    if (ev.pending && isLatestPage)
                        tail.push(toNotice(ev));
                }
                else if (isLatestPage) {
                    tail.push(toNotice(ev));
                }
            }
            if (tail.length)
                items = [...items, ...tail];
        };
        if (segments.length > 1 && currentSeq !== null) {
            const segIdx = segments.findIndex((s) => s.seq === currentSeq);
            const prevSeg = segIdx > 0 ? segments[segIdx - 1] : null;
            // Attach only cross-segment handoff boundary events at the top of the newer segment;
            // native switch notices stay anchored inside `prevSeg` to avoid duplication.
            if (!page.more && prevSeg) {
                const beforeEvents = takeEvents(events.filter((e) => e.afterSessionKey === prevSeg.sessionKey && e.transition === "handoff")).map(toNotice);
                if (beforeEvents.length)
                    items = [...beforeEvents, ...items];
                more = true;
            }
            interleaveForSession(targetKey, !isOlderSeg && !targetBefore, isOlderSeg);
            // If the latest segment has already grown past one page while a materialized handoff is still pending,
            // keep the pending notice visible on the first page even before the user scrolls back to the segment boundary.
            if (!isOlderSeg && !targetBefore && page.more) {
                const pendingNotices = takeEvents(events.filter((e) => e.pending && e.transition === "handoff")).map(toNotice);
                if (pendingNotices.length)
                    items = [...items, ...pendingNotices];
            }
        }
        else if (events.length) {
            interleaveForSession(targetKey, !before, false);
        }
        const oldestCursor = rawItems.length
            ? (view === "conversation" ? (rawItems[0].turnId ?? rawItems[0].id) : rawItems[0].id)
            : undefined;
        const segIdx = currentSeq !== null ? segments.findIndex((s) => s.seq === currentSeq) : -1;
        // Use raw cursors while paging within the latest segment so clients keep full view/epoch/advance checks.
        // Encode `seg:<seq>@<epoch>:<cursor>` for older segments so Core verifies the source segment epoch.
        const nextBefore = segments.length > 1 && currentSeq !== null
            ? (page.more && oldestCursor
                ? (isOlderSeg
                    ? `seg:${currentSeq}${page.epoch !== undefined ? `@${page.epoch}` : ""}:${oldestCursor}`
                    : undefined)
                : (!page.more && segIdx > 0
                    ? `seg:${segments[segIdx - 1].seq}:`
                    : undefined))
            : undefined;
        const translation = this.translation.settings();
        const rawVerdicts = this.translation.verdictsForItems(targetKey, rawItems);
        const translationVerdicts = isOlderSeg
            ? Object.fromEntries(Object.entries(rawVerdicts).map(([rawId, verdict]) => [displayIdByRaw.get(rawId) ?? rawId, verdict]))
            : rawVerdicts;
        // An untouched setting keeps the browser's local translation behavior.
        return {
            status: 200,
            body: {
                ...page,
                items: items.map(publicCliItem),
                more,
                ...(nextBefore !== undefined ? { nextBefore } : {}),
                ...(translation.version ? { translationEnabled: translation.available, translationAuto: translation.auto } : translation.auto ? { translationAuto: true } : {}),
                ...(Object.keys(translationVerdicts).length ? { translationVerdicts } : {}),
            },
        };
    }
    async translate(data) {
        const key = this.key(data.key);
        const { itemId, source, manual, settled } = data;
        if (!key || typeof itemId !== "string" || !itemId || itemId.length > 200 ||
            typeof source !== "string" || !source)
            return cliErrorResult("invalid");
        if (manual !== undefined && typeof manual !== "boolean")
            return cliErrorResult("invalid");
        if (settled !== undefined && typeof settled !== "boolean")
            return cliErrorResult("invalid");
        if (source.length > MAX_TRANSLATION_SOURCE)
            return { status: 200, body: { translation: null } };
        const isManual = manual === true;
        // Automatic translation stays gated off by default while model resources are tight;
        // older clients sending non-manual requests fall back to showing the manual button.
        if (!isManual && !isAutoTranslationEnabled())
            return { status: 200, body: { translation: null } };
        const isSettled = settled === true;
        let targetKey = key;
        let targetItemId = itemId;
        const segMatch = /^s(\d+):(.+)$/.exec(itemId);
        if (segMatch && this.extras.workbench) {
            const wb = this.extras.workbench.find(key);
            const segments = wb ? this.extras.workbench.segmentsOf(String(wb.id)) : [];
            if (wb && segments.length > 1) {
                if (/^s\d+:h:[0-9a-f]{16}$/.test(itemId)) {
                    const mapped = this.shortSegIds.get(`${String(wb.id)}\0${itemId}`);
                    if (!mapped)
                        return cliErrorResult("conflict", "历史消息引用已过期，请刷新会话");
                    const seg = segments.find((s) => s.seq === mapped.seq);
                    if (seg) {
                        targetKey = seg.sessionKey;
                        targetItemId = mapped.rawId;
                    }
                }
                else {
                    const seg = segments.find((s) => s.seq === Number(segMatch[1]));
                    if (seg) {
                        targetKey = seg.sessionKey;
                        targetItemId = segMatch[2];
                    }
                }
            }
        }
        const text = this.hub.translationSource(targetKey, targetItemId, source, { manual: isManual, settled: isSettled });
        if (!text)
            return { status: 200, body: { translation: null } };
        try {
            return { status: 200, body: await this.translation.translateDetailed(text, {
                    sessionKey: targetKey, itemId: targetItemId, manual: isManual,
                    stillCurrent: () => this.hub.cachedReply(targetKey, targetItemId)?.text === text,
                }) };
        }
        catch (error) {
            // the reason stays in Core's log (no text, no key): "翻译失败" alone hid a wrong address for days
            console.warn("[translation] failed:", error instanceof Error ? error.message : String(error));
            return { status: 422, body: { error: "翻译失败" } };
        }
    }
    /** `GET /search?q=`: sessions on the online computers whose messages hold every term. */
    async search(request) {
        const query = request.search.get("q") ?? "";
        if (!query.trim() || query.length > CLI_SEARCH.queryMax)
            return cliErrorResult("invalid");
        const hits = await this.hub.search(request.sessionId, query);
        return { status: 200, body: { hits } };
    }
    async skills(request) {
        const deviceId = request.search.get("deviceId"), engine = request.search.get("engine");
        const cwd = request.search.get("cwd") ?? "", key = request.search.get("key");
        const session = key ? parseCliKey(key) : null;
        if (!isCliDeviceId(deviceId) || !isCliEngine(engine) || cwd.length > CLI_LIMITS.cwd || (cwd && !isAbsoluteCwd(cwd)) ||
            (key && (!session || session.deviceId !== deviceId || session.engine !== engine)))
            return cliErrorResult("invalid");
        return { status: 200, body: await this.hub.skills(request.sessionId, deviceId, { engine, cwd, ...(session && { ref: session.ref }) }) };
    }
    /** `GET /models?deviceId=&engine=&accountId=`: the rows of that CLI's own model picker on the computer. */
    async models(request) {
        const deviceId = request.search.get("deviceId");
        const engine = request.search.get("engine");
        const accountId = request.search.get("accountId") ?? undefined;
        if (!isCliDeviceId(deviceId) || !isCliEngine(engine))
            return cliErrorResult("invalid");
        if (accountId !== undefined && !isCliAccountId(accountId))
            return cliErrorResult("invalid");
        return { status: 200, body: await this.hub.models(request.sessionId, deviceId, engine, accountId) };
    }
    listAccounts(request) {
        const deviceId = request.search.get("deviceId");
        if (!isCliDeviceId(deviceId))
            return cliErrorResult("invalid");
        return { status: 200, body: { accounts: this.hub.accounts(deviceId) } };
    }
    async upsertAccount(request, data) {
        const deviceId = data.deviceId;
        if (!isCliDeviceId(deviceId))
            return cliErrorResult("invalid");
        const input = parseCliAccountUpsertInput(data);
        if (!input)
            return cliErrorResult("invalid");
        if (input.id && this.extras.workbench?.isAccountReferenced(deviceId, input.id)) {
            const existing = this.hub.accounts(deviceId).find((a) => a.id === input.id);
            const changesIdentity = input.configDir !== undefined
                || input.mainDir !== undefined
                || (existing !== undefined && input.sharedHome !== undefined && input.sharedHome !== existing.sharedHome);
            if (changesIdentity) {
                return cliErrorResult("conflict", "该账号仍有绑定会话，仅支持修改名称；如需更改目录请新建账号");
            }
        }
        this.store.audit("cli.account_upsert", "device", deviceId, { sessionId: request.sessionId, engine: input.engine, id: input.id });
        const result = await this.hub.upsertAccount(request.sessionId, deviceId, input);
        return { status: 200, body: result };
    }
    async removeAccount(request, data) {
        const deviceId = data.deviceId;
        const accountId = data.id ?? data.accountId;
        if (!isCliDeviceId(deviceId) || !isCliAccountId(accountId))
            return cliErrorResult("invalid");
        if (this.extras.workbench?.isAccountReferenced(deviceId, accountId)) {
            return cliErrorResult("conflict", "仍有会话或待交接记录绑定到该账号，请先切换或归档后再移除");
        }
        this.store.audit("cli.account_remove", "device", deviceId, { sessionId: request.sessionId, accountId });
        const result = await this.hub.removeAccount(request.sessionId, deviceId, accountId);
        return { status: 200, body: result };
    }
    async setDefaultAccount(request, data) {
        const deviceId = data.deviceId;
        const accountId = data.id ?? data.accountId;
        if (!isCliDeviceId(deviceId) || !isCliAccountId(accountId))
            return cliErrorResult("invalid");
        this.store.audit("cli.account_default", "device", deviceId, { sessionId: request.sessionId, accountId });
        const result = await this.hub.setDefaultAccount(request.sessionId, deviceId, accountId);
        return { status: 200, body: result };
    }
    async probeAccounts(request, data) {
        const deviceId = data.deviceId;
        const accountId = data.id ?? data.accountId;
        if (!isCliDeviceId(deviceId))
            return cliErrorResult("invalid");
        if (accountId !== undefined && !isCliAccountId(accountId))
            return cliErrorResult("invalid");
        const includeQuota = typeof data.includeQuota === "boolean" ? data.includeQuota : undefined;
        const result = await this.hub.probeAccounts(request.sessionId, deviceId, accountId, includeQuota);
        return { status: 200, body: result };
    }
    async harnessStatus(request, data) {
        const deviceId = data.deviceId;
        if (!isCliDeviceId(deviceId))
            return cliErrorResult("invalid");
        const refresh = data.refresh === true ? true : undefined;
        const result = await this.hub.harnessStatus(request.sessionId, deviceId, refresh);
        return { status: 200, body: result };
    }
    async installHarness(request, data) {
        const { deviceId, engine } = data;
        if (!isCliDeviceId(deviceId) || !isCliEngine(engine) || engine === "zcode")
            return cliErrorResult("invalid");
        const audit = { sessionId: request.sessionId, engine };
        this.store.audit("cli.harness_install", "device", deviceId, audit);
        try {
            const harness = await this.hub.installHarness(request.sessionId, deviceId, engine);
            this.store.audit("cli.harness_install_result", "device", deviceId, { ...audit, ok: true, version: harness.version });
            return { status: 200, body: harness };
        }
        catch (error) {
            this.store.audit("cli.harness_install_result", "device", deviceId, { ...audit, ok: false, code: error instanceof CliOpError ? error.code : "unknown" });
            throw error;
        }
    }
    async upgradeHarness(request, data) {
        const deviceId = data.deviceId;
        const engine = data.engine;
        if (!isCliDeviceId(deviceId) || !isCliEngine(engine))
            return cliErrorResult("invalid");
        this.store.audit("cli.harness_upgrade", "device", deviceId, { sessionId: request.sessionId, engine });
        const result = await this.hub.upgradeHarness(request.sessionId, deviceId, engine);
        return { status: 200, body: result };
    }
    async authStart(request, data) {
        const deviceId = data.deviceId;
        if (!isCliDeviceId(deviceId))
            return cliErrorResult("invalid");
        const input = parseCliAuthStartInput(data);
        if (!input)
            return cliErrorResult("invalid");
        this.store.audit("cli.auth_start", "device", deviceId, { sessionId: request.sessionId, accountId: input.accountId, method: input.method });
        const result = await this.hub.authStart(request.sessionId, deviceId, input);
        return { status: 200, body: result };
    }
    async authSubmit(request, data) {
        const deviceId = data.deviceId;
        if (!isCliDeviceId(deviceId))
            return cliErrorResult("invalid");
        const input = parseCliAuthSubmitInput(data);
        if (!input)
            return cliErrorResult("invalid");
        // Never log the submitted authorization code or API key.
        this.store.audit("cli.auth_submit", "device", deviceId, { sessionId: request.sessionId, flowId: input.flowId });
        const result = await this.hub.authSubmit(request.sessionId, deviceId, input);
        return { status: 200, body: result };
    }
    async authCancel(request, data) {
        const deviceId = data.deviceId;
        const flowId = data.flowId;
        if (!isCliDeviceId(deviceId) || typeof flowId !== "string" || !flowId || flowId.length > 128)
            return cliErrorResult("invalid");
        const result = await this.hub.authCancel(request.sessionId, deviceId, flowId);
        return { status: 200, body: result };
    }
    getAuthFlow(request) {
        const deviceId = request.search.get("deviceId");
        const flowId = request.search.get("flowId");
        if (!isCliDeviceId(deviceId) || !flowId || flowId.length > 128)
            return cliErrorResult("invalid");
        return { status: 200, body: { flow: this.hub.getAuthFlow(deviceId, flowId) } };
    }
    async materializeHandoff(request, data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const key = this.key(data.key);
        if (!key)
            return cliErrorResult("invalid");
        const launch = this.launchOptions(data, parseCliKey(key).engine);
        if (!launch)
            return cliErrorResult("invalid", "模型或推理强度不可用");
        const res = await workbench.materializeForTerminal(request.sessionId, key, launch);
        return { status: 200, body: res };
    }
    async switchAccount(request, data) {
        const workbench = this.extras.workbench;
        if (!workbench)
            return cliErrorResult("not_found");
        const key = this.key(data.key);
        const accountId = data.accountId;
        const forceStop = data.forceStop === true;
        const expectedStartOpId = typeof data.expectedStartOpId === "string" && data.expectedStartOpId.length > 0 && data.expectedStartOpId.length <= 128
            ? data.expectedStartOpId
            : undefined;
        if (!key || !isCliAccountId(accountId))
            return cliErrorResult("invalid");
        this.store.audit("cli.switch_account", "cli_session", key, { sessionId: request.sessionId, accountId, forceStop });
        const result = await workbench.switchAccount(request.sessionId, key, accountId, forceStop, expectedStartOpId);
        return { status: 200, body: result };
    }
    /** `GET /dirs?deviceId=&path=`: the sub-folders of an absolute folder on the computer; no path lists its roots. */
    async dirs(request) {
        const deviceId = request.search.get("deviceId");
        const path = request.search.get("path") ?? "";
        if (!isCliDeviceId(deviceId) || path.length > 4096 || (path && !isAbsoluteCwd(path)))
            return cliErrorResult("invalid");
        return { status: 200, body: await this.hub.dirs(request.sessionId, deviceId, path) };
    }
    /** `GET /branches?deviceId=&cwd=`: local Git branches and cleanliness of `cwd` on the computer,
     * enriched with Core's saved named worktrees for that repository. */
    async branches(request) {
        const deviceId = request.search.get("deviceId");
        const cwd = request.search.get("cwd") ?? "";
        if (!isCliDeviceId(deviceId) || !isAbsoluteCwd(cwd))
            return cliErrorResult("invalid");
        const result = await this.hub.branches(request.sessionId, deviceId, cwd);
        if (!result.git)
            return { status: 200, body: result };
        const repoRoot = result.worktrees?.[0]?.path ?? cwd;
        const namedWorktrees = this.worktreeAliases.listForRepo(deviceId, repoRoot, result.worktrees);
        return { status: 200, body: { ...result, repoRoot, namedWorktrees } };
    }
    /** `GET /worktrees?deviceId=&repoRoot=`: user-named favorite worktrees for this account. */
    listWorktrees(request) {
        const deviceId = request.search.get("deviceId");
        const repoRoot = request.search.get("repoRoot");
        if (deviceId !== null && !isCliDeviceId(deviceId))
            return cliErrorResult("invalid");
        if (repoRoot !== null && (!deviceId || !isAbsoluteCwd(repoRoot)))
            return cliErrorResult("invalid");
        const worktrees = deviceId && repoRoot
            ? this.worktreeAliases.listForRepo(deviceId, repoRoot)
            : this.worktreeAliases.listAll(deviceId ?? undefined);
        return { status: 200, body: { worktrees } };
    }
    /** `POST /worktrees`: bind or update a user-named favorite worktree alias. */
    saveWorktree(request, data) {
        const { deviceId, repoRoot, path, name } = data;
        if (!isCliDeviceId(deviceId) || !isAbsoluteCwd(repoRoot) || !isAbsoluteCwd(path))
            return cliErrorResult("invalid");
        if (typeof name !== "string" || !name.trim() || name.trim().length > CLI_WORKTREE_NAME_MAX) {
            return cliErrorResult("invalid", "工作树名称不能为空且不能超过 60 个字");
        }
        this.store.audit("cli.worktree_save", "device", deviceId, { sessionId: request.sessionId, repoRoot, path });
        const worktree = this.worktreeAliases.upsert({ deviceId, repoRoot, path, name });
        return { status: 200, body: { worktree } };
    }
    /** `POST /worktrees/rename`: rename an existing worktree alias. */
    renameWorktree(request, data) {
        const { id, name } = data;
        if (typeof id !== "string" || id.length < 1 || id.length > 128)
            return cliErrorResult("invalid");
        if (typeof name !== "string" || !name.trim() || name.trim().length > CLI_WORKTREE_NAME_MAX) {
            return cliErrorResult("invalid", "工作树名称不能为空且不能超过 60 个字");
        }
        const worktree = this.worktreeAliases.rename(id, name);
        if (!worktree)
            return cliErrorResult("not_found");
        this.store.audit("cli.worktree_rename", "cli_worktree_alias", id, { sessionId: request.sessionId });
        return { status: 200, body: { worktree } };
    }
    /** `POST /worktrees/delete`: remove a worktree alias mapping (never touches disk). */
    deleteWorktree(request, data) {
        const { id } = data;
        if (typeof id !== "string" || id.length < 1 || id.length > 128)
            return cliErrorResult("invalid");
        if (!this.worktreeAliases.remove(id))
            return cliErrorResult("not_found");
        this.store.audit("cli.worktree_delete", "cli_worktree_alias", id, { sessionId: request.sessionId });
        return { status: 200, body: { ok: true } };
    }
    /** `POST /attach?key=&name=` with the file itself as the body. */
    async attach(request) {
        const key = this.key(request.search.get("key"));
        const name = request.search.get("name") ?? "";
        const bytes = request.bytes;
        if (!key || !name.trim() || name.length > CLI_ATTACH_NAME_MAX || !bytes)
            return cliErrorResult("invalid");
        if (bytes.length > CLI_ATTACH_MAX_BYTES)
            return cliErrorResult("too_large", "附件不能超过 8 MB");
        // the audit row says how big the file was, never its name or content
        this.store.audit("cli.attach", "cli_session", key, { sessionId: request.sessionId, size: bytes.length });
        return { status: 200, body: await this.hub.attach(request.sessionId, key, name, bytes) };
    }
    async uploadImage(request) {
        const key = this.key(request.search.get("key"));
        if (!key || !request.bytes || !request.imageOrigin || !this.extras.images)
            return cliErrorResult("invalid");
        const session = this.hub.session(key);
        if (!session)
            return cliErrorResult("not_found");
        return { status: 200, body: await this.extras.images.upload(session.deviceId, request.imageOrigin, Buffer.from(request.bytes)) };
    }
    /** `model` / `effort` / `permissions` of a start or continue body; null when one is malformed. */
    launchOptions(data, engine) {
        const { model, effort, permissions } = data;
        if (model !== undefined && model !== null && model !== "" && !isCliModel(model))
            return null;
        if (effort !== undefined && effort !== null && effort !== "" && !isCliEffort(engine, effort))
            return null;
        const mode = permissions === "auto" && engine === "claude" ? "ask" : CLI_PERMISSION_MODES.find((entry) => entry === permissions);
        if (permissions !== undefined && permissions !== null && (!mode || !cliPermissionModes(engine).includes(mode)))
            return null;
        return {
            ...(typeof model === "string" && model ? { model } : {}),
            ...(typeof effort === "string" && effort ? { effort } : {}),
            ...(mode ? { permissions: mode } : {}),
        };
    }
    async start(request, data) {
        const { deviceId, engine, cwd } = data;
        if (!isCliDeviceId(deviceId) || !isCliEngine(engine) || !isAbsoluteCwd(cwd))
            return cliErrorResult("invalid");
        const launch = this.launchOptions(data, engine);
        if (!launch)
            return cliErrorResult("invalid", "模型或推理强度不可用");
        const worktreeBranch = data.worktreeBranch;
        const worktreeBaseBranch = data.worktreeBaseBranch;
        const worktreeNameRaw = data.worktreeName;
        const requestId = data.requestId;
        const switchBranch = data.branch;
        const branchDirtyRaw = data.branchDirty;
        if (data.branchCreate !== undefined && typeof data.branchCreate !== "boolean")
            return cliErrorResult("invalid");
        const branchCreate = data.branchCreate === true;
        if (data.createDir !== undefined && typeof data.createDir !== "boolean")
            return cliErrorResult("invalid");
        const createDir = data.createDir === true;
        if (worktreeNameRaw !== undefined) {
            if (typeof worktreeNameRaw !== "string" || worktreeNameRaw.trim().length > CLI_WORKTREE_NAME_MAX) {
                return cliErrorResult("invalid", "工作树名称不能超过 60 个字");
            }
        }
        const worktreeName = typeof worktreeNameRaw === "string" && worktreeNameRaw.trim()
            ? worktreeNameRaw.trim()
            : undefined;
        const withWorktree = worktreeBranch !== undefined || requestId !== undefined || worktreeBaseBranch !== undefined || worktreeNameRaw !== undefined;
        if (withWorktree) {
            if (!isCliBranchName(worktreeBranch))
                return cliErrorResult("invalid");
            if (worktreeBaseBranch !== undefined && !isCliBranchName(worktreeBaseBranch))
                return cliErrorResult("invalid");
            if (typeof requestId !== "string" || requestId.length < 1 || requestId.length > 128)
                return cliErrorResult("invalid");
        }
        const branchDirty = branchDirtyRaw === "discard" || branchDirtyRaw === "keep" ? branchDirtyRaw : undefined;
        if (branchDirtyRaw !== undefined && !branchDirty)
            return cliErrorResult("invalid");
        if (switchBranch !== undefined) {
            if (!isCliBranchName(switchBranch) || withWorktree || createDir)
                return cliErrorResult("invalid");
        }
        if ((branchDirty || branchCreate) && switchBranch === undefined)
            return cliErrorResult("invalid");
        // A fork is a session of the same device and engine, one this Core knows; the device
        // gets its ref and decides how to resume it (a worktree start and a fork do not mix)
        let forkRef;
        let forkSourceKey;
        if (data.forkFrom !== undefined) {
            const source = this.key(data.forkFrom);
            const parsed = source ? parseCliKey(source) : null;
            if (!source || !parsed || withWorktree || createDir || switchBranch !== undefined)
                return cliErrorResult("invalid");
            if (parsed.deviceId !== deviceId || parsed.engine !== engine)
                return cliErrorResult("invalid");
            if (!this.hub.session(source))
                return cliErrorResult("not_found");
            forkSourceKey = source;
            forkRef = parsed.ref;
        }
        // a branch made from one reply ends there
        const forkAt = data.forkAt === undefined ? undefined : parseCliForkPoint(data.forkAt);
        if (forkAt === null || (forkAt && !forkRef))
            return cliErrorResult("invalid");
        if (createDir && withWorktree)
            return cliErrorResult("invalid", "新建目录不能同时新建工作树");
        this.store.audit("cli.start", "device", deviceId, {
            engine, cwd,
            ...(createDir ? { createDir: true } : {}),
            ...(switchBranch ? { branch: switchBranch } : {}),
            ...(switchBranch && branchDirty ? { branchDirty } : {}),
            ...(switchBranch && branchCreate ? { branchCreate: true } : {}),
            ...(withWorktree ? { worktree: worktreeBranch, ...(worktreeBaseBranch ? { worktreeBaseBranch } : {}) } : {}),
            ...(forkRef ? { forkFrom: forkRef } : {}),
            ...(forkAt ? { forkAt } : {}),
            ...launch, sessionId: request.sessionId,
        });
        const rawAccountId = data.accountId;
        if (rawAccountId !== undefined && !isCliAccountId(rawAccountId))
            return cliErrorResult("invalid");
        const accountId = rawAccountId ?? (forkSourceKey ? this.extras.workbench?.activeAccountIdFor(forkSourceKey) : undefined);
        const useWorktree = withWorktree && (this.extras.workbench || typeof this.hub.startWorktree === "function");
        const started = useWorktree
            ? (accountId !== undefined
                ? await this.hub.startWorktree(request.sessionId, deviceId, engine, cwd, worktreeBranch, requestId, launch, worktreeBaseBranch, undefined, undefined, accountId)
                : await this.hub.startWorktree(request.sessionId, deviceId, engine, cwd, worktreeBranch, requestId, launch, worktreeBaseBranch))
            : (forkAt !== undefined
                ? await this.hub.start(request.sessionId, deviceId, engine, cwd, forkRef, launch, createDir, switchBranch, undefined, undefined, branchDirty, branchCreate, accountId, undefined, forkAt)
                : accountId !== undefined
                    ? await this.hub.start(request.sessionId, deviceId, engine, cwd, forkRef, launch, createDir, switchBranch, undefined, undefined, branchDirty, branchCreate, accountId)
                    : await this.hub.start(request.sessionId, deviceId, engine, cwd, forkRef, launch, createDir, switchBranch, undefined, undefined, branchDirty, branchCreate));
        if (withWorktree) {
            if (started.cwd) {
                try {
                    const existing = this.worktreeAliases.findByPath(deviceId, started.cwd);
                    if (existing && !worktreeName) {
                        this.worktreeAliases.touchPath(deviceId, started.cwd);
                    }
                    else {
                        const aliasRepoRoot = this.hub.session?.(started.key)?.repoRoot
                            ?? this.worktreeAliases.findByPath(deviceId, cwd)?.repoRoot
                            ?? cwd;
                        this.worktreeAliases.upsert({
                            deviceId,
                            repoRoot: aliasRepoRoot,
                            path: started.cwd,
                            name: worktreeName ?? randomWorktreeName(),
                        });
                    }
                }
                catch {
                    // Non-fatal: the worktree session has already started.
                }
            }
        }
        else {
            try {
                this.worktreeAliases.touchPath(deviceId, cwd);
            }
            catch {
                // Non-fatal: recency ordering is best-effort.
            }
        }
        // A start that belongs to a pending branch row binds it, so the tree shows
        // the child as soon as the device has the session.
        const parentId = this.workbenchRef(data);
        if (parentId && this.extras.workbench) {
            try {
                this.extras.workbench.bind(parentId, started.key);
            }
            catch (error) {
                if (!(error instanceof CliOpError))
                    throw error;
            }
        }
        return { status: 200, body: { key: started.key, ...(started.cwd ? { cwd: started.cwd } : {}) } };
    }
    touchWorktreeForSession(key) {
        try {
            const session = this.hub.session?.(key);
            if (session?.deviceId && session.cwd) {
                this.worktreeAliases.touchPath(session.deviceId, session.cwd);
            }
        }
        catch {
            // Non-fatal: recency ordering is best-effort.
        }
    }
    async continueSession(request, data) {
        const key = this.key(data.key);
        if (!key)
            return cliErrorResult("invalid");
        const launch = this.launchOptions(data, parseCliKey(key).engine);
        if (!launch)
            return cliErrorResult("invalid", "模型或推理强度不可用");
        const bodyAccountId = data.accountId;
        if (bodyAccountId !== undefined && !isCliAccountId(bodyAccountId))
            return cliErrorResult("invalid");
        const workbench = this.extras.workbench;
        const wb = workbench?.find(key);
        const runContinue = async () => {
            const activeKey = workbench?.activeSessionKeyFor(key) ?? key;
            if (workbench?.hasPendingHandoff(activeKey)) {
                const res = await workbench.updatePendingLaunch(request.sessionId, activeKey, launch, bodyAccountId);
                return { status: 200, body: res };
            }
            const accountId = bodyAccountId ?? workbench?.activeAccountIdFor(activeKey);
            this.store.audit("cli.continue", "cli_session", activeKey, { sessionId: request.sessionId, ...launch, ...(accountId ? { accountId } : {}) });
            const continued = accountId !== undefined
                ? await this.hub.continueSession(request.sessionId, activeKey, launch, accountId)
                : await this.hub.continueSession(request.sessionId, activeKey, launch);
            this.touchWorktreeForSession(continued.key);
            return { status: 200, body: { key: continued.key } };
        };
        return wb && workbench ? workbench.withLock(String(wb.id), runContinue) : runContinue();
    }
    /** A separate route makes older Cores reject waiting actions instead of typing into the terminal. */
    async steerWaiting(request, data) {
        if (!this.extras.workbench)
            return cliErrorResult("not_found");
        const { questionId, interruptWaiting } = data;
        let waitingSteer;
        if (questionId === undefined && interruptWaiting === true) {
            waitingSteer = { interruptWaiting };
        }
        else if (interruptWaiting === undefined && typeof questionId === "string" && questionId.length > 0 && questionId.length <= CLI_LIMITS.requestId) {
            waitingSteer = { questionId };
        }
        else {
            return cliErrorResult("invalid");
        }
        if ("entryId" in data)
            return this.queueSteer(data, waitingSteer);
        return this.send(request, { ...data, delivery: "steer" }, waitingSteer);
    }
    async send(request, data, waitingSteer, regenerate = false) {
        const key = this.key(data.key);
        const text = data.text;
        if (!key || typeof text !== "string" || text.length < 1)
            return cliErrorResult("invalid");
        if (text.length > MAX_SEND_TEXT || utf8ByteLength(text) > MAX_SEND_TEXT)
            return cliErrorResult("too_large");
        const pasteRanges = parseCliPasteRanges(text, data.pasteRanges);
        if (data.pasteRanges !== undefined && !pasteRanges)
            return cliErrorResult("invalid");
        // The audit row records how much was sent, never the text itself.
        this.store.audit("cli.send", "cli_session", key, { sessionId: request.sessionId, length: text.length });
        this.extras.teams?.recordUserInput(key);
        const workbench = this.extras.workbench;
        const delivery = data.delivery;
        const contract = typeof data.clientMessageId === "string" || typeof data.requestId === "string" || delivery !== undefined;
        const claudeSettings = data.claudeSettings === undefined ? undefined : parseClaudeSettings(data.claudeSettings);
        if (claudeSettings === null || (claudeSettings && (!contract || !workbench || regenerate || delivery === "steer" ||
            data.revisesMessageId !== undefined || parseCliKey(key)?.engine !== "claude")))
            return cliErrorResult("invalid");
        if (contract && workbench) {
            if (!isCliDelivery(delivery))
                return cliErrorResult("invalid");
            const clientMessageId = data.clientMessageId;
            const requestId = data.requestId;
            if (typeof clientMessageId !== "string" || clientMessageId.length < 1 || clientMessageId.length > 128)
                return cliErrorResult("invalid");
            if (typeof requestId !== "string" || requestId.length < 1 || requestId.length > 128)
                return cliErrorResult("invalid");
            const revisesMessageId = data.revisesMessageId;
            if (revisesMessageId !== undefined && (typeof revisesMessageId !== "string" || revisesMessageId.length < 1 || revisesMessageId.length > 200))
                return cliErrorResult("invalid");
            const attachments = data.attachments;
            if (attachments !== undefined && (!Array.isArray(attachments) || attachments.length > 20 || attachments.some((entry) => typeof entry !== "string" || entry.length > 4096)))
                return cliErrorResult("invalid");
            const result = await workbench.submit(request.sessionId, key, {
                text,
                pasteRanges,
                delivery,
                clientMessageId,
                requestId,
                ...waitingSteer,
                claudeSettings,
                regenerate,
                ...(typeof revisesMessageId === "string" ? { revisesMessageId } : {}),
                ...(Array.isArray(attachments) ? { attachments: attachments } : {}),
            });
            this.touchWorktreeForSession(key);
            return { status: 200, body: { ...result, messageId: result.messageId } };
        }
        if (!contract && workbench?.hasPendingHandoff(key)) {
            const result = await workbench.submit(request.sessionId, key, {
                text,
                pasteRanges,
                delivery: "send",
                clientMessageId: randomUUID(),
                requestId: randomUUID(),
            });
            this.touchWorktreeForSession(key);
            return { status: 200, body: { turn: 0, started: !result.queued, ...result } };
        }
        const legacyTargetKey = workbench?.activeSessionKeyFor(key) ?? key;
        const deviceId = parseCliKey(legacyTargetKey).deviceId;
        this.extras.images?.publish(text, deviceId);
        const result = await this.hub.send(request.sessionId, legacyTargetKey, this.extras.images?.delivery(text, deviceId) ?? text, pasteRanges && { text, pasteRanges });
        this.touchWorktreeForSession(legacyTargetKey);
        return {
            status: 200,
            body: {
                turn: result.turn,
                started: result.started,
                ...(result.delivery ? { delivery: result.delivery } : {}),
                ...(result.waiting ? { waiting: true } : {}),
                ...(result.nativeQueued ? { nativeQueued: true } : {}),
                ...(result.held ? { held: true } : {}),
            },
        };
    }
    async interrupt(request, data) {
        const key = this.key(data.key) ?? this.workbenchRef(data);
        if (!key)
            return cliErrorResult("invalid");
        this.store.audit("cli.interrupt", "cli_session", key, { sessionId: request.sessionId });
        const workbench = this.extras.workbench;
        if (workbench && typeof data.requestId === "string") {
            // The queue pauses before the interrupt leaves, so nothing queued can
            // fire into the turn that follows (workbench plan section 3).
            const result = await workbench.stop(request.sessionId, key);
            return { status: 200, body: { outcome: result.outcome } };
        }
        const result = await this.hub.interrupt(request.sessionId, key);
        return { status: 200, body: { outcome: result.outcome } };
    }
    reorderSessions(data) {
        if (!Array.isArray(data.orders) || !data.orders.length || data.orders.length > 500)
            return cliErrorResult("invalid");
        const orders = [];
        for (const raw of data.orders) {
            if (!raw || typeof raw !== "object")
                return cliErrorResult("invalid");
            const entry = raw;
            const key = this.key(entry.key);
            if (!key)
                return cliErrorResult("invalid");
            const value = entry.sortOrder;
            if (value !== null && (typeof value !== "number" || !Number.isFinite(value) || value < -1e15 || value > 1e15)) {
                return cliErrorResult("invalid");
            }
            orders.push({ key, sortOrder: value });
        }
        const count = this.hub.reorder(orders);
        return { status: 200, body: { ok: true, count } };
    }
    hide(data) {
        if (typeof data.hidden !== "boolean")
            return cliErrorResult("invalid");
        if (Array.isArray(data.keys)) {
            if (!data.keys.length || data.keys.length > 500)
                return cliErrorResult("invalid");
            const keys = [];
            for (const raw of data.keys) {
                const key = this.key(raw);
                if (!key)
                    return cliErrorResult("invalid");
                keys.push(key);
            }
            const updated = this.hub.hideMany(keys, data.hidden);
            return updated.length ? { status: 200, body: { ok: true, count: updated.length } } : cliErrorResult("not_found");
        }
        const key = this.key(data.key);
        if (!key)
            return cliErrorResult("invalid");
        return this.hub.hide(key, data.hidden) ? { status: 200, body: { ok: true } } : cliErrorResult("not_found");
    }
    seen(data) {
        const attention = this.extras.attention;
        if (!attention)
            return cliErrorResult("not_found");
        const hasAll = Object.hasOwn(data, "all") && data.all !== undefined;
        const hasKey = Object.hasOwn(data, "key") && data.key !== undefined;
        if (hasAll === hasKey)
            return cliErrorResult("invalid");
        const hasSource = Object.hasOwn(data, "source") && data.source !== undefined;
        let source = "explicit";
        if (hasSource) {
            if (data.source !== "explicit" && data.source !== "desktop-auto" && data.source !== "mobile") {
                return cliErrorResult("invalid");
            }
            source = data.source;
        }
        if (hasAll) {
            if (data.all !== true || (hasSource && source !== "explicit"))
                return cliErrorResult("invalid");
            attention.seenAll();
            return { status: 200, body: { ok: true } };
        }
        const key = this.key(data.key);
        if (!key)
            return cliErrorResult("invalid");
        attention.seen(key, source);
        return { status: 200, body: { ok: true } };
    }
    draft(data) {
        const guard = this.extras.inputGuard;
        if (!guard)
            return cliErrorResult("not_found");
        const key = this.key(data.key);
        if (!key || typeof data.active !== "boolean")
            return cliErrorResult("invalid");
        guard.draft(key, data.active);
        return { status: 200, body: { ok: true } };
    }
    parseStatsParams(search) {
        const str = (key, max = 128) => {
            const v = search.get(key)?.trim();
            return v && v.length <= max ? v : undefined;
        };
        const tzRaw = search.get("tzOffsetMinutes")?.trim();
        const tzParsed = tzRaw !== undefined && tzRaw !== "" ? Number(tzRaw) : NaN;
        const tzOffsetMinutes = Number.isInteger(tzParsed) && tzParsed >= -720 && tzParsed <= 840 ? tzParsed : undefined;
        const limitRaw = search.get("limit")?.trim();
        const limitParsed = limitRaw !== undefined && limitRaw !== "" ? Number(limitRaw) : NaN;
        const limit = Number.isInteger(limitParsed) && limitParsed >= 1 && limitParsed <= 100 ? limitParsed : undefined;
        return {
            range: str("range", 24),
            from: str("from", 24),
            to: str("to", 24),
            agent: str("agent", 64),
            model: str("model", 160),
            deviceId: str("deviceId", 128),
            installationId: str("installationId", 128),
            mode: str("mode", 32),
            tzOffsetMinutes,
            cursor: str("cursor", 128),
            limit,
        };
    }
    async statsOverview(request) {
        const params = this.parseStatsParams(request.search);
        const tokendance = this.extras.tokendance;
        const devices = this.extras.devices?.() ?? [];
        if (!tokendance?.configured) {
            return {
                status: 200,
                body: {
                    configured: false,
                    period: params.range || "30d",
                    calendar: [],
                    devices: [],
                    availableAgents: [],
                    availableModels: [],
                },
            };
        }
        const identity = resolveOwnerNexIdentity(this.store);
        if (!identity) {
            return {
                status: 200,
                body: {
                    configured: true,
                    error: UNLINKED_NEX_IDENTITY_ERROR,
                    period: params.range || "30d",
                    calendar: [],
                    devices: [],
                    availableAgents: [],
                    availableModels: [],
                },
            };
        }
        return { status: 200, body: await tokendance.getOverview(identity, params, devices) };
    }
    async statsModels(request) {
        const params = this.parseStatsParams(request.search);
        const tokendance = this.extras.tokendance;
        const devices = this.extras.devices?.() ?? [];
        if (!tokendance?.configured) {
            return {
                status: 200,
                body: {
                    configured: false,
                    period: params.range || "30d",
                    models: [],
                    agents: [],
                    trendMode: params.mode || "by_model",
                    seriesKeys: [],
                    trendPoints: [],
                },
            };
        }
        const identity = resolveOwnerNexIdentity(this.store);
        if (!identity) {
            return {
                status: 200,
                body: {
                    configured: true,
                    error: UNLINKED_NEX_IDENTITY_ERROR,
                    period: params.range || "30d",
                    models: [],
                    agents: [],
                    trendMode: params.mode || "by_model",
                    seriesKeys: [],
                    trendPoints: [],
                },
            };
        }
        return { status: 200, body: await tokendance.getModels(identity, params, devices) };
    }
    async statsSkills(request) {
        const params = this.parseStatsParams(request.search);
        const tokendance = this.extras.tokendance;
        const devices = this.extras.devices?.() ?? [];
        if (!tokendance?.configured) {
            return {
                status: 200,
                body: { configured: false, period: params.range || "30d", items: [] },
            };
        }
        const identity = resolveOwnerNexIdentity(this.store);
        if (!identity) {
            return {
                status: 200,
                body: { configured: true, error: UNLINKED_NEX_IDENTITY_ERROR, period: params.range || "30d", items: [] },
            };
        }
        return { status: 200, body: await tokendance.getSkills(identity, params, devices) };
    }
    async statsQuotas(request) {
        const params = this.parseStatsParams(request.search);
        const tokendance = this.extras.tokendance;
        const devices = this.extras.devices?.() ?? [];
        if (!tokendance?.configured) {
            return { status: 200, body: { configured: false, devices: [] } };
        }
        const identity = resolveOwnerNexIdentity(this.store);
        if (!identity) {
            return { status: 200, body: { configured: true, error: UNLINKED_NEX_IDENTITY_ERROR, devices: [] } };
        }
        return { status: 200, body: await tokendance.getQuotas(identity, params, devices) };
    }
    async statsActivity(request) {
        const params = this.parseStatsParams(request.search);
        const tokendance = this.extras.tokendance;
        const devices = this.extras.devices?.() ?? [];
        if (!tokendance?.configured) {
            return { status: 200, body: { configured: false, period: params.range || "30d", items: [] } };
        }
        const identity = resolveOwnerNexIdentity(this.store);
        if (!identity) {
            return { status: 200, body: { configured: true, error: UNLINKED_NEX_IDENTITY_ERROR, period: params.range || "30d", items: [] } };
        }
        return { status: 200, body: await tokendance.getActivity(identity, params, devices) };
    }
}
const UNLINKED_NEX_IDENTITY_ERROR = "当前工作区尚未关联 NexorAI 账号";
const POST_ROUTES = new Set([
    "/api/cli-agents/file/site",
    "/api/cli-agents/translation-settings",
    "/api/cli-agents/translate",
    "/api/cli-agents/start",
    "/api/cli-agents/continue",
    "/api/cli-agents/send",
    "/api/cli-agents/regenerate",
    "/api/cli-agents/compact",
    "/api/cli-agents/steer-waiting",
    "/api/cli-agents/interrupt",
    "/api/cli-agents/probe",
    "/api/cli-agents/open-local",
    "/api/cli-agents/hide",
    "/api/cli-agents/answer",
    "/api/cli-agents/fork",
    "/api/cli-agents/fork-message",
    "/api/cli-agents/queue/edit",
    "/api/cli-agents/queue/withdraw",
    "/api/cli-agents/queue/steer",
    "/api/cli-agents/queue/resume",
    "/api/cli-agents/sessions/branch",
    "/api/cli-agents/sessions/reorder",
    "/api/cli-agents/sessions/rename",
    "/api/cli-agents/sessions/archive",
    "/api/cli-agents/sessions/restore",
    "/api/cli-agents/sessions/delete",
    "/api/cli-agents/sessions/switch-account",
    "/api/cli-agents/sessions/materialize-handoff",
    "/api/cli-agents/accounts/upsert",
    "/api/cli-agents/accounts/remove",
    "/api/cli-agents/accounts/default",
    "/api/cli-agents/accounts/probe",
    "/api/cli-agents/harnesses/status",
    "/api/cli-agents/harnesses/install",
    "/api/cli-agents/harnesses/upgrade",
    "/api/cli-agents/auth/start",
    "/api/cli-agents/auth/submit",
    "/api/cli-agents/auth/cancel",
    "/api/cli-agents/notes",
    "/api/cli-agents/notes/update",
    "/api/cli-agents/notes/delete",
    "/api/cli-agents/worktrees",
    "/api/cli-agents/worktrees/rename",
    "/api/cli-agents/worktrees/delete",
    "/api/cli-agents/uploads/prepare",
    "/api/cli-agents/uploads/complete",
    "/api/cli-agents/attach",
    "/api/cli-agents/images",
    "/api/cli-agents/seen",
    "/api/cli-agents/draft",
]);
const GET_ROUTES = new Set([
    "/api/cli-agents/auto-approval",
    "/api/cli-agents/auto-approval/history",
    "/api/cli-agents/file",
    "/api/cli-agents/session-summary",
    "/api/cli-agents/summary-settings",
    "/api/cli-agents/translation-settings",
    "/api/cli-agents/next-step/settings",
    "/api/cli-agents",
    "/api/cli-agents/items",
    "/api/cli-agents/requests",
    "/api/cli-agents/queue",
    "/api/cli-agents/send-receipt",
    "/api/cli-agents/supervision",
    "/api/cli-agents/pause",
    "/api/cli-agents/board",
    "/api/cli-agents/teams",
    "/api/cli-agents/team-settings",
    "/api/cli-agents/dispatch-defaults",
    "/api/cli-agents/sessions/git",
    "/api/cli-agents/notes",
    "/api/cli-agents/search",
    "/api/cli-agents/models",
    "/api/cli-agents/accounts",
    "/api/cli-agents/auth/flow",
    "/api/cli-agents/skills",
    "/api/cli-agents/dirs",
    "/api/cli-agents/branches",
    "/api/cli-agents/worktrees",
    "/api/cli-agents/timeline",
    "/api/cli-agents/stats/overview",
    "/api/cli-agents/stats/models",
    "/api/cli-agents/stats/skills",
    "/api/cli-agents/stats/quotas",
    "/api/cli-agents/stats/activity",
]);
const PUT_ROUTES = new Set([
    "/api/cli-agents/auto-approval",
    "/api/cli-agents/summary-settings",
    "/api/cli-agents/next-step/settings",
    "/api/cli-agents/supervision",
    "/api/cli-agents/pause",
    "/api/cli-agents/team-settings",
    "/api/cli-agents/dispatch-defaults",
]);
const TEAM_RUN_ACTION_RE = /^\/api\/cli-agents\/teams\/([A-Za-z0-9._-]{1,128})\/(pause|resume|cancel)$/;
const TEAM_WORKER_ACTION_RE = /^\/api\/cli-agents\/teams\/([A-Za-z0-9._-]{1,128})\/workers\/([a-z0-9._-]{1,64})\/(stop|retry)$/;
function parseTeamPostRoute(pathname) {
    const runMatch = TEAM_RUN_ACTION_RE.exec(pathname);
    if (runMatch)
        return { action: runMatch[2], runId: decodeURIComponent(runMatch[1]) };
    const workerMatch = TEAM_WORKER_ACTION_RE.exec(pathname);
    if (workerMatch)
        return {
            action: workerMatch[3] === "retry" ? "retry-worker" : "stop-worker",
            runId: decodeURIComponent(workerMatch[1]), workerName: decodeURIComponent(workerMatch[2]),
        };
    return null;
}
/** The delivery a workbench submit carries; absent means the legacy contract. */
function isCliDelivery(value) {
    return value === "send" || value === "queue" || value === "steer";
}
