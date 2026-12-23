// Codex session discovery (plan 3.3): `session_index.jsonl` for names and
// `sessions/YYYY/MM/DD/rollout-*.jsonl` for the sessions themselves. A rollout
// is identified by its first line (`session_meta`) and its tail; the middle of
// the file is never read here.
import { open, readdir, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { CLI_LIMITS, MAX_SESSIONS, isCliNativeId } from "../../../shared/cli-agents.ts";
import { codexContext } from "./context-usage.ts";
import { isCodexCompactRecord } from "./native-compact.ts";
import { CodexAppDb } from "./codex-app-db.ts";
import { codexPromptTitle, emptyCodexTitle, isNexAgentCodexTitle } from "./codex-title.ts";
import { clipUnits } from "./items.ts";
import { codexWriter } from "./liveness.ts";
const DAY_MS = 86_400_000;
const HEAD_BYTES = 256 * 1024;
const FIRST_LINE_MAX = 4 * 1024 * 1024;
const TAIL_BYTES = 64 * 1024;
const CONTEXT_SCAN_STEP = 256 * 1024;
const MAX_CONTEXT_LOOKBACK = 4 * 1024 * 1024;
const RUNNING_WINDOW_MS = 60_000;
/** `~/.codex` plus `CODEX_HOME`, without duplicates. */
export function codexHomes(env = process.env, home = os.homedir()) {
    const dirs = [path.resolve(home, ".codex")];
    const extra = env.CODEX_HOME?.trim();
    if (extra)
        dirs.push(path.resolve(extra));
    const seen = new Set();
    return dirs.filter((dir) => {
        const key = process.platform === "win32" ? dir.toLowerCase() : dir;
        if (seen.has(key))
            return false;
        seen.add(key);
        return true;
    });
}
function asRec(value) {
    return value && typeof value === "object" && !Array.isArray(value) ? value : null;
}
function text(value) {
    return typeof value === "string" && value !== "" ? value : undefined;
}
/** The cases that are not user conversations: subagents (including Guardian),
 * `codex exec` and SDK runs. */
export function isExcludedCodexSession(meta) {
    if (meta.threadSource === "subagent")
        return true;
    const source = meta.source;
    if (source === "exec")
        return true;
    const sourceRec = asRec(source);
    if (sourceRec && "subagent" in sourceRec && sourceRec.subagent)
        return true;
    if (typeof source === "string" && source.startsWith("subagent"))
        return true;
    const originator = meta.originator;
    if (originator === "codex_exec" || originator?.startsWith("codex_sdk_"))
        return true;
    return false;
}
/** Where the session is open, from the originator and source. */
export function codexLiveIn(meta) {
    if (meta.originator === "Codex Desktop" || meta.originator === "codex_work_desktop")
        return "desktop";
    const originator = meta.originator ?? "";
    if (meta.source === "cli" || /^(codex_cli|codex-tui|codex_tui|codex_exec)/.test(originator))
        return "terminal";
    return undefined;
}
function parseMeta(record) {
    if (record.type !== "session_meta")
        return null;
    const payload = asRec(record.payload);
    const id = text(payload?.id);
    if (!payload || !id || !isCliNativeId(id))
        return null;
    const git = asRec(payload.git);
    const forked = text(payload.forked_from_id);
    const rawTs = text(payload.timestamp) ?? text(record.timestamp);
    const parsedTs = rawTs ? Date.parse(rawTs) : NaN;
    return {
        id,
        forkedFrom: forked && forked !== id && isCliNativeId(forked) ? forked : undefined,
        cwd: text(payload.cwd),
        originator: text(payload.originator),
        source: payload.source,
        threadSource: text(payload.thread_source),
        gitBranch: text(git?.branch),
        cliVersion: text(payload.cli_version),
        createdAt: Number.isFinite(parsedTs) && parsedTs > 0 ? Math.round(parsedTs) : undefined,
    };
}
// ---------------------------------------------------------------------------
// reading helpers
async function readRange(handle, position, length) {
    const buf = Buffer.alloc(length);
    let read = 0;
    while (read < length) {
        const { bytesRead } = await handle.read(buf, read, length - read, position + read);
        if (bytesRead === 0)
            break;
        read += bytesRead;
    }
    return buf.subarray(0, read);
}
function jsonLines(lines) {
    const out = [];
    for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("{"))
            continue;
        try {
            const rec = asRec(JSON.parse(trimmed));
            if (rec)
                out.push(rec);
        }
        catch {
            // cut or half-written
        }
    }
    return out;
}
function contentText(content) {
    if (typeof content === "string")
        return content;
    if (!Array.isArray(content))
        return undefined;
    const parts = [];
    for (const block of content) {
        const b = asRec(block);
        if (b && (b.type === "input_text" || b.type === "text") && typeof b.text === "string")
            parts.push(b.text);
    }
    return parts.length ? parts.join("\n") : undefined;
}
function firstUserText(records) {
    for (const rec of records) {
        const payload = asRec(rec.payload);
        if (!payload)
            continue;
        let value;
        if (rec.type === "event_msg" && payload.type === "user_message")
            value = text(payload.message);
        else if (rec.type === "response_item" && payload.type === "message" && payload.role === "user")
            value = contentText(payload.content);
        else if (rec.type === "event_msg" && payload.type === "item_completed") {
            const item = asRec(payload.item);
            if (item?.type === "UserMessage")
                value = contentText(item.content);
        }
        const title = codexPromptTitle(value);
        if (title)
            return title;
    }
    return undefined;
}
async function parseHead(file, size, onError) {
    let handle;
    try {
        handle = await open(file, "r");
        let length = Math.min(size, HEAD_BYTES);
        let buf = await readRange(handle, 0, length);
        // session_meta can carry large instructions: grow until the first line is whole
        while (buf.indexOf(10) < 0 && length < Math.min(size, FIRST_LINE_MAX)) {
            length = Math.min(size, FIRST_LINE_MAX, length * 2);
            buf = await readRange(handle, 0, length);
        }
        const lines = buf.toString("utf8").split("\n");
        const complete = buf.length < size ? lines.slice(0, -1) : lines;
        const records = jsonLines(complete);
        const meta = records.length > 0 ? parseMeta(records[0]) : null;
        const info = { size, meta };
        const user = firstUserText(records);
        if (user)
            info.firstUser = user;
        for (const rec of records) {
            if (rec.type === "turn_context") {
                const model = text(asRec(rec.payload)?.model);
                if (model)
                    info.model = model;
                break;
            }
        }
        return info;
    }
    catch (error) {
        if (error?.code !== "ENOENT")
            onError?.(error);
        return { size, meta: null };
    }
    finally {
        await handle?.close().catch(() => { });
    }
}
const TURN_START = new Set(["task_started", "turn_started"]);
const TURN_END = new Set(["task_complete", "turn_complete", "turn_aborted"]);
async function parseTail(file, size, mtimeMs) {
    const info = { size, mtimeMs };
    let handle;
    try {
        handle = await open(file, "r");
        const from = Math.max(0, size - TAIL_BYTES);
        const buf = await readRange(handle, from, size - from);
        const lines = buf.toString("utf8").split("\n");
        if (from > 0)
            lines.shift();
        let compacted = false;
        for (const rec of jsonLines(lines)) {
            if (isCodexCompactRecord(rec)) {
                compacted = true;
                info.context = undefined;
            }
            if (typeof rec.timestamp === "string") {
                const ts = Date.parse(rec.timestamp);
                if (Number.isFinite(ts))
                    info.lastTimestamp = ts;
            }
            const payload = asRec(rec.payload);
            if (rec.type === "event_msg") {
                const kind = payload?.type;
                if (typeof kind === "string") {
                    if (TURN_START.has(kind) || TURN_END.has(kind)) {
                        info.open = TURN_START.has(kind);
                        info.turnId = text(payload?.turn_id);
                        info.aborted = kind === "turn_aborted";
                    }
                    else if (kind === "token_count")
                        info.context = codexContext(payload) ?? info.context;
                }
            }
            else if (rec.type === "turn_context") {
                const model = text(payload?.model);
                if (model)
                    info.model = model;
            }
        }
        // Walk further back (up to 4 MiB) if a large trailing tool output pushed token_count / turn_context past 64 KB.
        if (from > 0 && ((!compacted && !info.context) || !info.model || info.open === undefined)) {
            const firstNl = buf.indexOf(0x0a);
            let carry = firstNl >= 0 ? buf.subarray(0, firstNl) : buf;
            let cursor = from;
            const stopAt = Math.max(0, size - MAX_CONTEXT_LOOKBACK);
            while (cursor > stopAt && ((!compacted && !info.context) || !info.model || info.open === undefined)) {
                const nextFrom = Math.max(stopAt, cursor - CONTEXT_SCAN_STEP);
                const chunk = await readRange(handle, nextFrom, cursor - nextFrom);
                const combined = carry.length > 0 ? Buffer.concat([chunk, carry]) : chunk;
                const nl = nextFrom > 0 ? combined.indexOf(0x0a) : -1;
                if (nextFrom > 0 && nl < 0) {
                    carry = combined;
                    cursor = nextFrom;
                    continue;
                }
                const parseSlice = nextFrom > 0 ? combined.subarray(nl + 1) : combined;
                carry = nextFrom > 0 ? combined.subarray(0, nl) : Buffer.alloc(0);
                const recs = jsonLines(parseSlice.toString("utf8").split("\n"));
                for (let i = recs.length - 1; i >= 0; i -= 1) {
                    const rec = recs[i];
                    if (isCodexCompactRecord(rec))
                        compacted = true;
                    const payload = asRec(rec.payload);
                    if (rec.type === "event_msg") {
                        const kind = payload?.type;
                        if (typeof kind === "string") {
                            if (info.open === undefined && (TURN_START.has(kind) || TURN_END.has(kind))) {
                                info.open = TURN_START.has(kind);
                                info.turnId = text(payload?.turn_id);
                                info.aborted = kind === "turn_aborted";
                            }
                            if (!compacted && !info.context && kind === "token_count")
                                info.context = codexContext(payload);
                        }
                    }
                    else if (!info.model && rec.type === "turn_context") {
                        const model = text(payload?.model);
                        if (model)
                            info.model = model;
                    }
                    if (info.context && info.model && info.open !== undefined)
                        break;
                }
                cursor = nextFrom;
            }
        }
    }
    catch {
        // an unreadable tail leaves the defaults
    }
    finally {
        await handle?.close().catch(() => { });
    }
    return info;
}
/** Read the exact rollout at send time: discovery may not have polled since Stop. */
export async function codexTurnClosed(file) {
    const meta = await stat(file);
    return (await parseTail(file, meta.size, meta.mtimeMs)).open === false;
}
/** Whether a turn began in what the rollout gained after `offset`. */
export async function codexTurnStartedSince(file, offset) {
    const handle = await open(file, "r");
    try {
        const { size } = await handle.stat();
        if (size <= offset)
            return false;
        return /"type":\s*"(?:task|turn)_started"/.test((await readRange(handle, offset, Math.min(size - offset, 1024 * 1024))).toString("utf8"));
    }
    finally {
        await handle.close();
    }
}
/** Bind an explicit steer to the active rollout turn when the CLI records its id. */
export async function activeCodexTurn(file) {
    const meta = await stat(file);
    const tail = await parseTail(file, meta.size, meta.mtimeMs);
    return tail.open === false ? null : tail.turnId;
}
export async function lastCodexTurnAborted(file) {
    if (!file)
        return false;
    const meta = await stat(file).catch(() => null);
    return !!meta && (await parseTail(file, meta.size, meta.mtimeMs)).aborted === true;
}
export class CodexScanner {
    home;
    options;
    indexOffset = 0;
    indexPartial = Buffer.alloc(0);
    names = new Map();
    renameAttempts = new Map();
    renaming = false;
    heads = new Map();
    tails = new Map();
    constructor(home, options = {}) {
        this.home = home;
        this.options = options;
        this.appDb = new CodexAppDb(home, {
            exclude: isExcludedCodexSession,
            historyDays: options.historyDays,
            maxSessions: options.maxSessions,
            ...(options.appDbFileExists ? { fileExists: options.appDbFileExists } : {}),
            ...(options.onError ? { onError: options.onError } : {}),
        });
    }
    /** All sessions (or the last `historyDays` when configured), newest first, including natively archived sessions. */
    async scan(options = {}) {
        const now = options.now ?? Date.now();
        await this.readIndex();
        const files = await this.listRollouts(now);
        const keep = new Set(files.map((f) => f.file));
        for (const key of this.heads.keys())
            if (!keep.has(key))
                this.heads.delete(key);
        for (const key of this.tails.keys())
            if (!keep.has(key))
                this.tails.delete(key);
        // one row per thread id; the newest segment file wins
        const byId = new Map();
        for (let i = 0; i < files.length; i += 8) {
            const batch = await Promise.all(files.slice(i, i + 8).map(async (f) => ({ file: f, head: await this.head(f) })));
            for (const { file, head } of batch) {
                const meta = head.meta;
                if (!meta || isExcludedCodexSession(meta))
                    continue;
                const previous = byId.get(meta.id);
                if (!previous || file.mtimeMs > previous.file.mtimeMs)
                    byId.set(meta.id, { file, head, meta });
            }
        }
        const limit = this.options.maxSessions ?? MAX_SESSIONS;
        const allEntries = [...byId.values()];
        const activeRollouts = allEntries.filter((e) => !e.file.archived).sort((a, b) => b.file.mtimeMs - a.file.mtimeMs);
        const archivedRollouts = allEntries.filter((e) => e.file.archived).sort((a, b) => b.file.mtimeMs - a.file.mtimeMs);
        const chosen = [...activeRollouts.slice(0, limit), ...archivedRollouts.slice(0, Math.max(0, limit - activeRollouts.length))];
        const includeIds = this.options.includeIds?.();
        if (includeIds && includeIds.size > 0) {
            const chosenIds = new Set(chosen.map((entry) => entry.meta.id));
            for (const id of includeIds) {
                if (chosenIds.has(id))
                    continue;
                const extra = byId.get(id);
                if (extra) {
                    chosen.push(extra);
                    chosenIds.add(id);
                }
            }
        }
        const rollouts = [];
        for (const entry of chosen)
            rollouts.push({ ...entry, tail: await this.tail(entry.file) });
        const appChats = (await this.appDb.scan(now)).filter((chat) => !byId.has(chat.nativeId));
        const activeTurns = await this.appDb.activeTurns([
            ...rollouts.filter(({ tail }) => tail.open === undefined).map(({ meta }) => meta.id),
            ...appChats.map((chat) => chat.nativeId),
        ]);
        const writer = this.options.writer ?? ((home, id, at) => codexWriter(home, id, { now: at }));
        const rows = rollouts.map(({ file, head, meta, tail }) => this.row(file, head, meta, tail, activeTurns.has(meta.id), now, writer));
        // chats that exist only in the App's database
        for (const chat of appChats) {
            if (rows.length >= limit)
                break;
            const startedAt = activeTurns.get(chat.nativeId);
            const recent = startedAt !== undefined && now - startedAt <= RUNNING_WINDOW_MS;
            const running = !chat.archived && activeTurns.has(chat.nativeId) && (recent || writer(this.home, chat.nativeId, now) === "yes");
            rows.push(running ? { ...chat, state: "running", lastActivityAt: Math.max(chat.lastActivityAt, startedAt ?? 0) } : chat);
        }
        this.syncNames(rows, byId, now);
        return rows;
    }
    syncNames(rows, sources, now) {
        const update = this.options.updateNames;
        if (!update || this.renaming)
            return;
        const batch = new Map();
        for (const [id, attempt] of this.renameAttempts)
            if (attempt.retryAt <= now)
                this.renameAttempts.delete(id);
        for (const row of rows) {
            const id = row.nativeId;
            const stored = this.appDb.nexagentNames.get(id);
            if (!stored && sources.get(id)?.meta.originator !== "nexbot")
                continue;
            const name = this.names.get(id) ?? stored?.name;
            if (!isNexAgentCodexTitle(id, name) || name === row.title || !row.title || this.renameAttempts.get(id)?.title === row.title)
                continue;
            batch.set(id, row.title);
            this.renameAttempts.set(id, { title: row.title, retryAt: now + 60_000 });
            if (batch.size === 8)
                break;
        }
        if (!batch.size)
            return;
        // A slow or unavailable CLI must not delay discovery, history or message delivery.
        this.renaming = true;
        void update(this.home, batch).catch(() => { }).finally(() => { this.renaming = false; });
    }
    /** The App-database reader of this home, for the bridge to read a chat's items. */
    appDb;
    row(file, head, meta, tail, historyActive, now, writer) {
        let state;
        let writerUnknown = false;
        const open = tail.open ?? historyActive;
        if (open && now - file.mtimeMs <= RUNNING_WINDOW_MS)
            state = "running";
        else {
            const who = writer(this.home, meta.id, now);
            if (who === "yes")
                state = open ? "running" : "idle";
            else {
                state = "stopped";
                writerUnknown = who === "unknown";
            }
        }
        const stored = this.appDb.nexagentNames.get(meta.id);
        const name = this.names.get(meta.id) ?? stored?.name;
        const title = isNexAgentCodexTitle(meta.id, name) && (stored || meta.originator === "nexbot")
            ? head.firstUser ?? stored?.title ?? emptyCodexTitle(meta.id) : name ?? head.firstUser ?? "";
        const row = {
            engine: "codex",
            nativeId: meta.id,
            configDir: clipUnits(this.home, CLI_LIMITS.configDir),
            cwd: clipUnits(meta.cwd ?? "", CLI_LIMITS.cwd),
            title: clipUnits(title, CLI_LIMITS.title),
            state,
            lastActivityAt: Math.max(0, Math.round(tail.lastTimestamp ?? file.mtimeMs)),
            ...(meta.createdAt !== undefined && meta.createdAt > 0 ? { createdAt: meta.createdAt } : {}),
            transcript: file.file,
        };
        if (meta.gitBranch)
            row.gitBranch = clipUnits(meta.gitBranch, CLI_LIMITS.gitBranch);
        const liveIn = state === "stopped" ? undefined : codexLiveIn(meta);
        if (liveIn)
            row.liveIn = liveIn;
        const model = tail.model ?? head.model;
        if (model)
            row.model = clipUnits(model, CLI_LIMITS.model);
        if (meta.cliVersion)
            row.cliVersion = clipUnits(meta.cliVersion, CLI_LIMITS.cliVersion);
        if (tail.context)
            row.context = tail.context;
        // discovery keeps it only when that thread is in the list too
        if (meta.forkedFrom)
            row.forkOf = meta.forkedFrom;
        if ((file.archived || this.appDb.archivedIds.has(meta.id)) && state !== "running")
            row.archived = true;
        if (writerUnknown)
            row.writerUnknown = true;
        return row;
    }
    async head(f) {
        const cached = this.heads.get(f.file);
        // the first line never changes; a missing title or meta is looked at again when the file grew
        if (cached && (cached.firstUser || cached.size === f.size))
            return cached;
        let failed = false;
        const info = await parseHead(f.file, f.size, (error) => {
            failed = true;
            this.options.onError?.(error);
        });
        if (!failed)
            this.heads.set(f.file, info);
        return info;
    }
    async tail(f) {
        const cached = this.tails.get(f.file);
        if (cached && cached.size === f.size && cached.mtimeMs === f.mtimeMs)
            return cached;
        const info = await parseTail(f.file, f.size, f.mtimeMs);
        // With overlapping reads a large tool result can displace the last marker
        // from the tail, without changing the turn state seen in the earlier scan.
        if (info.open === undefined && cached && f.size >= cached.size && f.size - cached.size < TAIL_BYTES)
            info.open = cached.open;
        this.tails.set(f.file, info);
        return info;
    }
    async listRollouts(now) {
        const root = path.join(this.home, "sessions");
        const days = this.options.historyDays;
        const cutoff = days === undefined ? Number.NEGATIVE_INFINITY : now - days * DAY_MS;
        // directory names are local dates; one day of slack covers time zones
        const dirCutoff = days === undefined ? Number.NEGATIVE_INFINITY : cutoff - 2 * DAY_MS;
        const reportErr = (error) => {
            if (error?.code !== "ENOENT")
                this.options.onError?.(error);
        };
        const dirs = [];
        for (const year of await numericDirs(root, 4, reportErr)) {
            for (const month of await numericDirs(path.join(root, year), 2, reportErr)) {
                for (const day of await numericDirs(path.join(root, year, month), 2, reportErr)) {
                    const date = Date.UTC(Number(year), Number(month) - 1, Number(day));
                    if (date >= dirCutoff)
                        dirs.push(path.join(root, year, month, day));
                }
            }
        }
        const out = [];
        for (const dir of dirs) {
            let names;
            try {
                names = await readdir(dir);
            }
            catch (error) {
                reportErr(error);
                continue;
            }
            for (const name of names) {
                if (!name.startsWith("rollout-") || !name.endsWith(".jsonl"))
                    continue;
                const file = path.join(dir, name);
                try {
                    const info = await stat(file);
                    if (info.isFile() && info.mtimeMs >= cutoff)
                        out.push({ file, size: info.size, mtimeMs: info.mtimeMs, archived: false });
                }
                catch (error) {
                    reportErr(error);
                }
            }
        }
        const archivedRoot = path.join(this.home, "archived_sessions");
        try {
            for (const name of await readdir(archivedRoot)) {
                if (!name.startsWith("rollout-") || !name.endsWith(".jsonl"))
                    continue;
                const file = path.join(archivedRoot, name);
                try {
                    const info = await stat(file);
                    if (info.isFile())
                        out.push({ file, size: info.size, mtimeMs: info.mtimeMs, archived: true });
                }
                catch (error) {
                    reportErr(error);
                }
            }
        }
        catch (error) {
            reportErr(error);
        }
        return out;
    }
    /** Incremental read of session_index.jsonl: a later line for an id wins. */
    async readIndex() {
        const file = path.join(this.home, "session_index.jsonl");
        let size;
        try {
            size = (await stat(file)).size;
        }
        catch {
            this.indexOffset = 0;
            this.indexPartial = Buffer.alloc(0);
            this.names.clear();
            return;
        }
        if (size < this.indexOffset + this.indexPartial.length) {
            this.indexOffset = 0;
            this.indexPartial = Buffer.alloc(0);
            this.names.clear();
        }
        const from = this.indexOffset + this.indexPartial.length;
        if (size === from)
            return;
        let handle;
        try {
            handle = await open(file, "r");
            const fresh = await readRange(handle, from, size - from);
            const data = Buffer.concat([this.indexPartial, fresh]);
            const last = data.lastIndexOf(10);
            if (last < 0) {
                this.indexPartial = data;
                return;
            }
            this.indexPartial = Buffer.from(data.subarray(last + 1));
            this.indexOffset += last + 1;
            for (const rec of jsonLines(data.toString("utf8", 0, last).split("\n"))) {
                const id = text(rec.id);
                const name = text(rec.thread_name)?.trim();
                if (id && name)
                    this.names.set(id, name);
            }
        }
        catch {
            // retried by the next scan
        }
        finally {
            await handle?.close().catch(() => { });
        }
    }
}
async function numericDirs(dir, digits, onError) {
    try {
        const entries = await readdir(dir, { withFileTypes: true });
        return entries
            .filter((e) => e.isDirectory() && new RegExp(`^\\d{${digits}}$`).test(e.name))
            .map((e) => e.name)
            .sort();
    }
    catch (error) {
        onError?.(error);
        return [];
    }
}
