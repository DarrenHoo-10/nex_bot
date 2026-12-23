// ZCode harness storage and installation discovery.
//
// ZCode stores its sessions in one SQLite database at `~/.zcode/cli/db/db.sqlite`
// (tables `session`, `message`, `part`, `session_runtime_presence`). The reader
// opens it read-only, never writes to it, and gracefully yields no rows when
// missing or unreadable. Live PIDs in `session_runtime_presence` (excluding our
// own managed `app-server` PIDs) mark externally running ZCode Desktop sessions
// as `running`; inactive sessions report `stopped` so NexAgent can resume them.
import { execFile } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { resolveCli } from "./launch.ts";
import { cacheHitRate } from "./context-usage.ts";
import { CLI_LIMITS, ITEM_TEXT_MAX, MAX_SESSIONS, PAGE_SIZE, isCliNativeId, } from "../../../shared/cli-agents.ts";
import { COMPACT_TEXT, buildAssistantItem, buildNoticeItem, buildThinkingItem, buildToolItem, buildUserItem, clipUnits, imageLocator, itemHasImage, localImageLinks, } from "./items.ts";
const POLL_MS = 30_000;
const REG_TIMEOUT_MS = 3000;
const AUXILIARY_TASK_TYPES = new Set([
    "subagent_child",
    "selection_side_chat",
    "workflow_child",
    "nested_workflow_child",
]);
const ZCODE_RUNNING_TASK_STATUSES = new Set(["running", "streaming", "in_progress", "working"]);
const ZCODE_WAITING_TASK_STATUSES = new Set(["waiting", "waiting_for_input", "needs_input", "awaiting_approval", "pending_input"]);
function classifyZcodeTaskStatus(raw) {
    if (typeof raw !== "string")
        return null;
    const status = raw.trim().toLowerCase();
    if (!status)
        return null;
    if (ZCODE_RUNNING_TASK_STATUSES.has(status))
        return "running";
    if (ZCODE_WAITING_TASK_STATUSES.has(status))
        return "waiting";
    return null;
}
function isRec(value) {
    return typeof value === "object" && value !== null && !Array.isArray(value);
}
const str = (value, max) => (typeof value === "string" ? clipUnits(value, max) : "");
/** Default ZCode CLI home directory (`~/.zcode/cli`, or `ZCODE_CLI_HOME`). */
export function defaultZcodeHome(homedir, env = process.env) {
    const override = env.ZCODE_CLI_HOME?.trim();
    if (override)
        return override;
    const home = homedir ?? env.USERPROFILE ?? env.HOME ?? os.homedir();
    return path.join(home, ".zcode", "cli");
}
/** Existing default ZCode homes, like claudeConfigDirs(): `~/.zcode/cli`. */
export function zcodeHomes(homedir, env = process.env) {
    const dir = defaultZcodeHome(homedir, env);
    return dir && existsSync(dir) ? [dir] : [];
}
/** Resolves the SQLite database file inside a ZCode home (`db/db.sqlite`, with legacy `db.sqlite` fallback). */
export function resolveZcodeDbPath(home) {
    const nested = path.join(home, "db", "db.sqlite");
    if (existsSync(nested))
        return nested;
    const flat = path.join(home, "db.sqlite");
    if (existsSync(flat))
        return flat;
    return nested;
}
/** Resolves ZCode Desktop's `v2/tasks-index.sqlite` sibling when `home` is `~/.zcode/cli`. */
export function resolveZcodeTasksIndexPath(home) {
    if (path.basename(home).toLowerCase() !== "cli")
        return null;
    const candidate = path.join(path.dirname(home), "v2", "tasks-index.sqlite");
    return existsSync(candidate) ? candidate : null;
}
/** A cheap liveness probe: signal 0 throws when the pid is gone. */
export function pidAlive(pid) {
    if (!Number.isSafeInteger(pid) || pid <= 0)
        return false;
    try {
        process.kill(pid, 0);
        return true;
    }
    catch (error) {
        return error.code === "EPERM";
    }
}
function isHiddenMessage(data) {
    if (data.visibility === "model-only")
        return true;
    if (isRec(data.metadata)) {
        if (data.metadata.visibility === "model-only")
            return true;
        if (isRec(data.metadata.runtimeMessage))
            return true;
    }
    return false;
}
/** One read-only handle over ZCode's `db.sqlite`, with a small cache so the
 * scanners' 2 s and 15 s rounds do not reopen SQLite on every tick. */
export class ZcodeDb {
    home;
    db = null;
    openedAt = 0;
    hasTaskType = null;
    lastRequests = new Map();
    options;
    constructor(home, options = {}) {
        this.home = home;
        this.options = options;
    }
    file() {
        return this.options.dbFile || resolveZcodeDbPath(this.home);
    }
    /** Whether this database file currently exists on disk. */
    async exists() {
        if (this.options.dbFile) {
            try {
                return (await stat(this.options.dbFile)).isFile();
            }
            catch {
                return false;
            }
        }
        return zcodeHomeExists(this.home);
    }
    open() {
        if (this.db && Date.now() - this.openedAt < POLL_MS)
            return this.db;
        this.db?.close();
        this.db = null;
        this.hasTaskType = null;
        const file = this.file();
        if (!existsSync(file))
            return null;
        try {
            this.db = this.options.open ? this.options.open(file) : new DatabaseSync(file, { readOnly: true });
            this.openedAt = Date.now();
            return this.db;
        }
        catch {
            return null;
        }
    }
    close() {
        try {
            this.db?.close();
        }
        catch {
            // already closed
        }
        this.db = null;
        this.hasTaskType = null;
        this.lastRequests.clear();
    }
    sessionHasTaskType(db) {
        if (this.hasTaskType !== null)
            return this.hasTaskType;
        try {
            const cols = db.prepare("PRAGMA table_info(session)").all();
            this.hasTaskType = cols.some((col) => col.name === "task_type");
        }
        catch {
            this.hasTaskType = false;
        }
        return this.hasTaskType;
    }
    /** Whether an external (non-NexAgent) ZCode process currently holds this session. */
    isRunningExternally(sessionId, ignorePids) {
        const db = this.open();
        if (!db)
            return false;
        const alive = this.options.pidAlive ?? pidAlive;
        const ignored = ignorePids ?? this.options.ignorePids?.();
        try {
            const rows = db.prepare("SELECT process_id FROM session_runtime_presence WHERE session_id=?").all(sessionId);
            return rows.some((row) => {
                const pid = Number(row.process_id);
                return (!ignored || !ignored.has(pid)) && alive(pid);
            });
        }
        catch {
            return false;
        }
    }
    tasksIndexFile() {
        if (this.options.tasksIndexFile !== undefined)
            return this.options.tasksIndexFile || null;
        if (this.options.dbFile)
            return null;
        return resolveZcodeTasksIndexPath(this.home);
    }
    /** Reads ZCode Desktop's `tasks-index.sqlite` (read-only) to learn archive/delete flags and live task_status. */
    readTasksIndexState() {
        const archived = new Set();
        const deleted = new Set();
        const status = new Map();
        const file = this.tasksIndexFile();
        if (!file || !existsSync(file))
            return { archived, deleted, status };
        let db = null;
        try {
            db = new DatabaseSync(file, { readOnly: true });
            db.exec("PRAGMA query_only = 1; PRAGMA busy_timeout = 100");
            const cols = new Set(db.prepare("PRAGMA table_info(tasks)").all().map((c) => String(c.name)));
            if (!cols.has("task_id"))
                return { archived, deleted, status };
            const hasCliDeleted = cols.has("cli_deleted");
            const hasTaskStatus = cols.has("task_status");
            const fields = ["task_id", "archived", "deleted"];
            if (hasCliDeleted)
                fields.push("cli_deleted");
            if (hasTaskStatus)
                fields.push("task_status");
            const filter = [
                "archived = 1",
                "deleted = 1",
                ...(hasCliDeleted ? ["cli_deleted = 1"] : []),
                ...(hasTaskStatus ? ["task_status IS NOT NULL"] : []),
            ].join(" OR ");
            for (const row of db.prepare(`SELECT ${fields.join(", ")} FROM tasks WHERE ${filter}`).all()) {
                const id = str(row.task_id, 200);
                if (!id)
                    continue;
                if (Number(row.deleted) === 1 || (hasCliDeleted && Number(row.cli_deleted) === 1))
                    deleted.add(id);
                else if (Number(row.archived) === 1)
                    archived.add(id);
                if (hasTaskStatus) {
                    const parsed = classifyZcodeTaskStatus(row.task_status);
                    if (parsed)
                        status.set(id, parsed);
                }
            }
        }
        catch {
            // Desktop tasks index missing or locked: fall back to db.sqlite alone.
        }
        finally {
            try {
                db?.close();
            }
            catch { /* ignore */ }
        }
        return { archived, deleted, status };
    }
    /** Sessions that currently have an active turn or queued input recorded in `db.sqlite`. */
    activeDbSessions(db) {
        const active = new Set();
        for (const sql of [
            "SELECT DISTINCT session_id FROM turn_usage WHERE status = 'running'",
            "SELECT DISTINCT session_id FROM session_input WHERE status = 'admitted'",
        ]) {
            try {
                for (const row of db.prepare(sql).all()) {
                    const id = str(row.session_id, 200);
                    if (id)
                        active.add(id);
                }
            }
            catch {
                // Older or minimal fixture schema without `turn_usage` / `session_input`.
            }
        }
        return active;
    }
    /** Whether an assistant message with `finish = "tool-calls"` still has an unfinished tool part. */
    hasRunningToolPart(db, messageId) {
        try {
            const rows = db.prepare("SELECT data FROM part WHERE message_id=?").all(messageId);
            for (const row of rows) {
                const data = isRec(row.data) ? row.data : safeJson(row.data);
                if (!data || data.type !== "tool" || !isRec(data.state))
                    continue;
                const st = typeof data.state.status === "string" ? data.state.status.toLowerCase() : "";
                if (st === "running" || st === "pending")
                    return true;
            }
        }
        catch {
            // part table unreadable
        }
        return false;
    }
    /** Whether the latest message of an externally opened session indicates an active in-progress turn. */
    hasInProgressMessage(db, sessionId) {
        try {
            const latest = db
                .prepare("SELECT id, data FROM message WHERE session_id=? ORDER BY sequence DESC LIMIT 1")
                .get(sessionId);
            if (!latest)
                return false;
            const data = isRec(latest.data) ? latest.data : safeJson(latest.data);
            if (!data)
                return false;
            if (data.role === "user")
                return !isHiddenMessage(data);
            if (data.role === "assistant") {
                if (isRec(data.error))
                    return false;
                const time = isRec(data.time) ? data.time : null;
                const completed = time ? Number(time.completed) : NaN;
                if (!Number.isFinite(completed) || completed <= 0)
                    return true;
                if (data.finish === "tool-calls" && typeof latest.id === "string" && latest.id) {
                    return this.hasRunningToolPart(db, latest.id);
                }
            }
        }
        catch {
            // best-effort check
        }
        return false;
    }
    /** Every non-auxiliary session worth reporting, newest first (active and archived).
     * Deleted rows are left out; a live external pid marks the row `opened`, and
     * only an actually executing turn marks it `running` / `waiting`. */
    scan(options) {
        const db = this.open();
        if (!db)
            return [];
        const alive = this.options.pidAlive ?? pidAlive;
        const ignored = options?.ignorePids ?? this.options.ignorePids?.();
        const desktopState = this.readTasksIndexState();
        try {
            const presence = new Map();
            const sessionsByPid = new Map();
            for (const row of db.prepare("SELECT session_id, process_id FROM session_runtime_presence").all()) {
                const session = str(row.session_id, 200);
                if (!session)
                    continue;
                const pid = Number(row.process_id);
                if (!Number.isInteger(pid) || pid <= 1 || ignored?.has(pid))
                    continue;
                if (!alive(pid))
                    continue;
                const list = presence.get(session) ?? [];
                if (!list.includes(pid))
                    list.push(pid);
                presence.set(session, list);
                let pidSessions = sessionsByPid.get(pid);
                if (!pidSessions) {
                    pidSessions = new Set();
                    sessionsByPid.set(pid, pidSessions);
                }
                pidSessions.add(session);
            }
            const activeInDb = presence.size > 0 ? this.activeDbSessions(db) : new Set();
            const purged = new Set();
            try {
                for (const row of db.prepare("SELECT session_id FROM session_purge").all()) {
                    const id = str(row.session_id, 200);
                    if (id)
                        purged.add(id);
                }
            }
            catch {
                // Older schema without `session_purge`.
            }
            const withTaskType = this.sessionHasTaskType(db);
            const sql = withTaskType
                ? `SELECT id, directory, title, version, time_created, time_updated, time_archived, time_deleted, parent_id, task_type
           FROM session WHERE time_deleted IS NULL ORDER BY time_updated DESC LIMIT ?`
                : `SELECT id, directory, title, version, time_created, time_updated, time_archived, time_deleted, parent_id
           FROM session WHERE time_deleted IS NULL ORDER BY time_updated DESC LIMIT ?`;
            const rows = db.prepare(sql).all(MAX_SESSIONS * 2);
            const filtered = [];
            for (const row of rows) {
                if (withTaskType && typeof row.task_type === "string" && AUXILIARY_TASK_TYPES.has(row.task_type))
                    continue;
                const id = str(row.id, 200);
                const timeUpdated = Number(row.time_updated);
                if (!id || !Number.isSafeInteger(timeUpdated))
                    continue;
                if (purged.has(id) || desktopState.deleted.has(id))
                    continue;
                const pids = presence.get(id);
                const sharedPid = Boolean(pids?.some((pid) => (sessionsByPid.get(pid)?.size ?? 0) > 1));
                const opened = Boolean(pids && pids.length > 0);
                let running = false;
                let waiting = false;
                if (opened) {
                    const indexed = desktopState.status.get(id);
                    if (indexed === "running")
                        running = true;
                    else if (indexed === "waiting")
                        waiting = true;
                    else
                        running = activeInDb.has(id) || this.hasInProgressMessage(db, id);
                }
                filtered.push({
                    id,
                    directory: str(row.directory, CLI_LIMITS.cwd),
                    title: str(row.title, CLI_LIMITS.title),
                    version: row.version === null || row.version === undefined ? null : str(row.version, CLI_LIMITS.cliVersion),
                    timeCreated: Number(row.time_created) || timeUpdated,
                    timeUpdated,
                    archived: (row.time_archived !== null && row.time_archived !== undefined) || desktopState.archived.has(id),
                    opened,
                    running,
                    ...(waiting ? { waiting: true } : {}),
                    ...(pids?.length ? { pids } : {}),
                    ...(sharedPid ? { sharedPid: true } : {}),
                    parentId: row.parent_id === null || row.parent_id === undefined ? null : str(row.parent_id, 200),
                });
                if (filtered.length >= MAX_SESSIONS)
                    break;
            }
            this.attachMetadata(db, filtered);
            if (this.lastRequests.size > filtered.length) {
                const ids = new Set(filtered.map(row => row.id));
                for (const id of this.lastRequests.keys())
                    if (!ids.has(id))
                        this.lastRequests.delete(id);
            }
            return filtered;
        }
        catch {
            return [];
        }
    }
    /** Natively archives or restores a ZCode session in `db.sqlite` and ZCode Desktop's `tasks-index.sqlite`. */
    setArchived(sessionId, archived) {
        const file = this.file();
        if (!existsSync(file))
            return false;
        let found = false;
        const at = Date.now();
        const db = new DatabaseSync(file);
        try {
            db.exec("PRAGMA busy_timeout = 5000");
            const res = db.prepare("UPDATE session SET time_archived = ? WHERE id = ? AND time_deleted IS NULL").run(archived ? at : null, sessionId);
            if (Number(res.changes) > 0)
                found = true;
        }
        finally {
            db.close();
        }
        const tasksFile = this.tasksIndexFile();
        if (tasksFile && existsSync(tasksFile)) {
            const tdb = new DatabaseSync(tasksFile);
            try {
                tdb.exec("PRAGMA busy_timeout = 5000");
                const res = tdb.prepare("UPDATE tasks SET archived = ?, updated_at = ? WHERE task_id = ? AND deleted = 0").run(archived ? 1 : 0, at, sessionId);
                if (Number(res.changes) > 0)
                    found = true;
            }
            catch {
                // Ignore if Desktop tasks schema differs; db.sqlite already updated.
            }
            finally {
                tdb.close();
            }
        }
        this.close();
        return found;
    }
    /** Permanently marks a ZCode session deleted in `db.sqlite` (`softDeleteSession`) and ZCode Desktop's `tasks-index.sqlite`. */
    deleteSession(sessionId) {
        const file = this.file();
        if (!existsSync(file))
            return false;
        let found = false;
        const at = Date.now();
        const db = new DatabaseSync(file);
        try {
            db.exec("PRAGMA busy_timeout = 5000");
            const res = db.prepare("UPDATE session SET time_deleted = coalesce(time_deleted, ?) WHERE id = ?").run(at, sessionId);
            if (Number(res.changes) > 0)
                found = true;
        }
        finally {
            db.close();
        }
        const tasksFile = this.tasksIndexFile();
        if (tasksFile && existsSync(tasksFile)) {
            const tdb = new DatabaseSync(tasksFile);
            try {
                tdb.exec("PRAGMA busy_timeout = 5000");
                const cols = new Set(tdb.prepare("PRAGMA table_info(tasks)").all().map((c) => String(c.name)));
                const sql = cols.has("cli_deleted")
                    ? "UPDATE tasks SET deleted = 1, cli_deleted = 1, updated_at = ? WHERE task_id = ?"
                    : "UPDATE tasks SET deleted = 1, updated_at = ? WHERE task_id = ?";
                const res = tdb.prepare(sql).run(at, sessionId);
                if (Number(res.changes) > 0)
                    found = true;
            }
            catch {
                // Ignore if Desktop tasks schema differs; db.sqlite already marked deleted.
            }
            finally {
                tdb.close();
            }
        }
        this.close();
        return found;
    }
    latestContext(id) {
        const db = this.open();
        const row = { id };
        if (db)
            this.attachMetadata(db, [row]);
        return row.context;
    }
    attachMetadata(db, rows) {
        if (!rows.length)
            return;
        let usage;
        try {
            // The message and its request counters can commit in either order. Only the
            // matching request measures the window. All main prompts contribute to cache hits.
            usage = db.prepare(`WITH requests AS (
        SELECT assistant_message_id=? AS matched, query_source='main_turn' AND status='completed' AS main,
               input_tokens, output_tokens, cache_read_input_tokens,
               input_tokens>0 AND cache_read_input_tokens BETWEEN 0 AND input_tokens AS has_cache
        FROM model_usage WHERE session_id=?
      ) SELECT MAX(main) FILTER (WHERE matched) AS completed,
               MAX(input_tokens + output_tokens) FILTER (WHERE matched AND main) AS used,
               SUM(cache_read_input_tokens) FILTER (WHERE main AND has_cache) AS hits,
               SUM(input_tokens) FILTER (WHERE main AND has_cache) AS inputs FROM requests`);
        }
        catch { /* Older CLI versions only persist per-message counters. */ }
        try {
            const stmt = db.prepare("SELECT id, data FROM message WHERE session_id=? ORDER BY sequence DESC LIMIT 64");
            for (const row of rows) {
                for (const msg of stmt.iterate(row.id)) {
                    const data = isRec(msg.data) ? msg.data : safeJson(msg.data);
                    if (!data)
                        continue;
                    const kind = isRec(data.semantics) ? data.semantics.kind : undefined;
                    // Until the first post-compaction request lands, the previous window is obsolete.
                    if (kind === "compact_summary" || (data.role === "user" && !kind && isRec(data.summary)))
                        break;
                    if (data.role !== "assistant" || (kind && kind !== "assistant_response") || data.error)
                        continue;
                    const providerId = typeof data.providerId === "string" ? data.providerId.trim() : "";
                    const modelId = typeof data.modelId === "string" ? data.modelId.trim() : "";
                    if (modelId) {
                        const model = clipUnits(providerId ? `${providerId}/${modelId}` : modelId, CLI_LIMITS.model);
                        if (row.model && row.model !== model)
                            break;
                        row.model = model;
                    }
                    row.context = this.requestContext(usage, row.id, String(msg.id), data.tokens);
                    if (row.context)
                        break;
                }
            }
        }
        catch {
            // metadata is best-effort
        }
    }
    requestContext(usage, id, messageId, tokens) {
        const prior = this.lastRequests.get(id);
        if (prior?.messageId === messageId)
            return prior.context;
        let counts;
        try {
            counts = usage?.get(messageId, id);
        }
        catch { /* The message counters remain usable if aggregation fails. */ }
        if (counts?.completed === 0)
            return undefined;
        const { total, input, output, cache } = isRec(tokens) ? tokens : {};
        const used = typeof counts?.used === "number" && counts.used > 0 ? counts.used
            : typeof total === "number" && total > 0 ? total
                : typeof input === "number" && input > 0 && typeof output === "number" && output >= 0 ? input + output : 0;
        if (!Number.isSafeInteger(used) || used <= 0)
            return undefined;
        const context = { used };
        const sessionRate = counts?.completed === 1 ? cacheHitRate(counts.hits, counts.inputs) : undefined;
        const rate = sessionRate ?? cacheHitRate(isRec(cache) ? cache.read : undefined, input);
        if (rate !== undefined)
            context.cacheHitRate = rate;
        if (sessionRate !== undefined)
            this.lastRequests.set(id, { messageId, context });
        return context;
    }
    /** Last persisted `message.sequence` for `sessionId`, or -1 when none exist. */
    lastSequence(sessionId) {
        const db = this.open();
        if (!db)
            return -1;
        try {
            const row = db
                .prepare("SELECT MAX(sequence) AS m FROM message WHERE session_id=?")
                .get(sessionId);
            return row?.m !== null && row?.m !== undefined && Number.isSafeInteger(Number(row.m)) ? Number(row.m) : -1;
        }
        catch {
            return -1;
        }
    }
    /** Incrementally reads persisted messages with `sequence > afterSequence` in ascending order. */
    readAfter(sessionId, afterSequence, limit = 200) {
        const db = this.open();
        if (!db)
            return { items: [], maxSequence: afterSequence };
        try {
            const rows = db
                .prepare("SELECT id, time_created, data, sequence FROM message WHERE session_id=? AND sequence>? ORDER BY sequence ASC LIMIT ?")
                .all(sessionId, afterSequence, limit);
            if (!rows.length)
                return { items: [], maxSequence: afterSequence };
            const parts = this.partsOf(rows.map((row) => String(row.id)));
            const collected = [];
            let maxSequence = afterSequence;
            for (const row of rows) {
                const seqNum = Number(row.sequence);
                if (Number.isSafeInteger(seqNum) && seqNum > maxSequence)
                    maxSequence = seqNum;
                const msgId = String(row.id);
                const data = isRec(row.data) ? row.data : safeJson(row.data);
                if (!data)
                    continue;
                const role = data.role === "assistant" ? "assistant" : data.role === "user" ? "user" : null;
                if (!role || isHiddenMessage(data))
                    continue;
                const messageParts = parts.get(msgId) ?? [];
                const ts = Number((isRec(data.time) ? data.time : {}).created) || Number(row.time_created) || 0;
                const baseSeq = Number.isSafeInteger(seqNum) && seqNum >= 0 ? (seqNum + 1) * 1000 : undefined;
                const items = zcodeMessageItems(role, msgId, ts, data, messageParts, this.home, imageLocator);
                items.forEach((entry, idx) => {
                    collected.push(baseSeq !== undefined ? { ...entry, seq: baseSeq + Math.min(idx, 499) } : entry);
                });
            }
            return { items: collected, maxSequence };
        }
        catch {
            return { items: [], maxSequence: afterSequence };
        }
    }
    /** One transcript page, oldest first. `before` is the item id the page ends
     * right before. Hidden/model-only messages are skipped; reasoning, tools,
     * compaction notices and images are mapped to wire-safe CliItems. */
    async page(sessionId, options = {}) {
        const limit = Math.min(Math.max(1, options.limit ?? PAGE_SIZE), 200);
        const db = this.open();
        if (!db)
            return { items: [], more: false };
        try {
            const collected = [];
            let boundary = null;
            let boundaryMsgId = null;
            if (options.before) {
                boundaryMsgId = baseMessageId(options.before);
                const found = db
                    .prepare("SELECT sequence s FROM message WHERE id=? AND session_id=? LIMIT 1")
                    .get(boundaryMsgId, sessionId);
                if (!found || found.s === null || found.s === undefined)
                    return { items: [], more: false };
                boundary = Number(found.s);
            }
            const step = 120;
            let floor = boundary === null ? Number.MAX_SAFE_INTEGER : boundary + 1;
            for (;;) {
                const rows = db
                    .prepare("SELECT id, time_created, data, sequence FROM message WHERE session_id=? AND sequence<? ORDER BY sequence DESC LIMIT ?")
                    .all(sessionId, floor, step);
                if (!rows.length)
                    break;
                floor = Math.min(...rows.map((row) => Number(row.sequence)));
                const parts = this.partsOf(rows.map((row) => String(row.id)));
                for (const row of rows) {
                    const msgId = String(row.id);
                    const data = isRec(row.data) ? row.data : safeJson(row.data);
                    if (!data)
                        continue;
                    const role = data.role === "assistant" ? "assistant" : data.role === "user" ? "user" : null;
                    if (!role || isHiddenMessage(data))
                        continue;
                    const messageParts = parts.get(msgId) ?? [];
                    const ts = Number((isRec(data.time) ? data.time : {}).created) || Number(row.time_created) || 0;
                    const seqNum = Number(row.sequence);
                    const baseSeq = Number.isSafeInteger(seqNum) && seqNum >= 0 ? (seqNum + 1) * 1000 : undefined;
                    let items = zcodeMessageItems(role, msgId, ts, data, messageParts, this.home, imageLocator, options.rawTools).map((entry, idx) => (baseSeq !== undefined ? { ...entry, seq: baseSeq + Math.min(idx, 499) } : entry));
                    if (boundaryMsgId && msgId === boundaryMsgId && options.before) {
                        const cut = items.findIndex((item) => item.id === options.before);
                        items = cut >= 0 ? items.slice(0, cut) : [];
                    }
                    // `collected` accumulates newest-first, then reverses at the end
                    for (let i = items.length - 1; i >= 0; i--)
                        collected.push(items[i]);
                }
                if (collected.length > limit)
                    break;
            }
            const more = collected.length > limit;
            const items = collected.slice(0, limit);
            items.reverse();
            return { items, more };
        }
        catch {
            return { items: [], more: false };
        }
    }
    imageSource(sessionId, itemId, locator) {
        const msgId = baseMessageId(itemId);
        const row = this.open()?.prepare("SELECT data FROM message WHERE id=? AND session_id=?").get(msgId, sessionId);
        const data = safeJson(row?.data);
        if (!data || isHiddenMessage(data))
            return;
        if (data.role !== "user" && data.role !== "assistant")
            return;
        let source;
        const items = zcodeMessageItems(data.role, msgId, 0, data, this.partsOf([msgId]).get(msgId) ?? [], this.home, (offset, candidate) => {
            const ref = imageLocator(offset, candidate);
            if (ref === locator)
                source = candidate;
            return ref;
        });
        if (!source || !items.some((item) => itemHasImage(item, itemId, locator)))
            return;
        // ZCode stores uploaded image artifacts as `.txt` files containing a `data:image/...;base64,...` URI.
        if (source.kind === "file" && /\.txt$/i.test(source.value)) {
            return readDataUrlArtifact(source.value);
        }
        return source;
    }
    /** The parts of a batch of messages, in sequence order. */
    partsOf(messageIds) {
        const grouped = new Map();
        if (!messageIds.length)
            return grouped;
        const db = this.open();
        if (!db)
            return grouped;
        const placeholders = messageIds.map(() => "?").join(",");
        try {
            const rows = db
                .prepare(`SELECT message_id, data, sequence FROM part WHERE message_id IN (${placeholders}) ORDER BY sequence`)
                .all(...messageIds);
            for (const row of rows) {
                const id = String(row.message_id);
                const data = isRec(row.data) ? row.data : safeJson(row.data);
                if (!data)
                    continue;
                const list = grouped.get(id) ?? [];
                list.push(data);
                grouped.set(id, list);
            }
        }
        catch {
            // no parts readable: the page comes back textless
        }
        return grouped;
    }
    /** What the poll-based watch compares; any change means "page again". */
    async marker(sessionId) {
        const db = this.open();
        if (!db)
            return "";
        try {
            const row = db.prepare("SELECT time_updated FROM session WHERE id=? AND time_deleted IS NULL").get(sessionId);
            if (!row || !Number.isSafeInteger(Number(row.time_updated)))
                return "";
            const count = this.messageCount(sessionId);
            return `${row.time_updated}:${count}`;
        }
        catch {
            return "";
        }
    }
    messageCount(sessionId) {
        const db = this.open();
        if (!db)
            return 0;
        try {
            return Number(db.prepare("SELECT COUNT(*) n FROM message WHERE session_id=?").get(sessionId)?.n ?? 0);
        }
        catch {
            return 0;
        }
    }
}
function baseMessageId(itemId) {
    return itemId.replace(/:(?:[pt]\d+|err)$/, "");
}
function safeJson(value) {
    if (typeof value !== "string" || !value)
        return null;
    try {
        const parsed = JSON.parse(value);
        return isRec(parsed) ? parsed : null;
    }
    catch {
        return null;
    }
}
const ARTIFACT_TEXT_MAX_BYTES = 16 * 1024 * 1024;
function sanitizeArtifactSegment(value) {
    return value.replace(/[^a-zA-Z0-9._-]/g, "_").slice(0, 120) || "unknown";
}
function readDataUrlArtifact(file) {
    try {
        const info = statSync(file);
        if (!info.isFile() || info.size <= 0 || info.size > ARTIFACT_TEXT_MAX_BYTES)
            return undefined;
        const raw = readFileSync(file, "utf8").trim();
        const prefix = /^data:image\/[\w.+-]+;base64,/i.exec(raw);
        if (!prefix)
            return undefined;
        return { kind: "inline", value: raw.slice(prefix[0].length) };
    }
    catch {
        return undefined;
    }
}
function artifactFile(home, uri) {
    let url;
    try {
        url = new URL(uri);
    }
    catch {
        return null;
    }
    if (url.protocol !== "zcode-artifact:")
        return null;
    try {
        const sessionId = decodeURIComponent(url.hostname);
        const artifactId = decodeURIComponent(url.pathname.replace(/^\/+/, ""));
        if (!sessionId || !artifactId || sessionId.includes("..") || artifactId.includes("..") || artifactId.includes("/") || artifactId.includes("\\")) {
            return null;
        }
        const dir = path.join(home, "artifacts", sanitizeArtifactSegment(sessionId));
        const direct = path.join(dir, artifactId);
        if (existsSync(direct))
            return direct;
        if (!existsSync(dir))
            return null;
        const match = readdirSync(dir).find((entry) => entry.includes(artifactId) && /\.(?:png|jpe?g|webp|txt)$/i.test(entry));
        return match ? path.join(dir, match) : null;
    }
    catch {
        return null;
    }
}
function extractImageRef(part, home, imageRef) {
    if (part.type !== "file" || part.synthetic === true || typeof part.url !== "string")
        return null;
    if (typeof part.mime !== "string" || !part.mime.startsWith("image/"))
        return null;
    const prefix = /^data:image\/[\w.+-]+;base64,/i.exec(part.url);
    if (prefix)
        return imageRef(0, { kind: "inline", value: part.url.slice(prefix[0].length) });
    if (part.url.startsWith("file://")) {
        try {
            return imageRef(0, { kind: "file", value: fileURLToPath(part.url) });
        }
        catch {
            return null;
        }
    }
    if (part.url.startsWith("zcode-artifact://")) {
        const file = artifactFile(home, part.url);
        if (file)
            return imageRef(0, { kind: "file", value: file });
    }
    return null;
}
/** Maps one ZCode message + its ordered parts into wire-safe CliItems.
 * Preserves `id = msgId` for a message's primary text item so existing callers
 * and `before` cursors remain stable. */
export function zcodeMessageItems(role, id, ts, data, parts, home, imageRef, rawTools) {
    const ctx = { segment: id, offset: 0, imageRef };
    if (role === "user") {
        const text = messageText(parts);
        const images = [];
        for (const part of parts) {
            if (images.length >= CLI_LIMITS.images)
                break;
            const ref = extractImageRef(part, home, imageRef);
            if (ref)
                images.push(ref);
        }
        if (!text && !images.length)
            return [];
        return [localImageLinks(buildUserItem({ id, ts, text, ...(images.length ? { images } : {}) }), ctx)];
    }
    const out = [];
    const textChunks = [];
    const images = [];
    let textCount = 0;
    const flushText = (partSeq, final) => {
        if (!textChunks.length && !images.length)
            return;
        const text = textChunks.join("\n\n");
        const caption = [text, ...images.map((ref) => `![图片](${ref})`)].filter(Boolean).join("\n\n");
        textChunks.length = 0;
        images.length = 0;
        if (!caption)
            return;
        const itemId = final && textCount === 0 ? id : `${id}:t${partSeq}`;
        textCount += 1;
        out.push(localImageLinks(buildAssistantItem({ id: itemId, ts, text: caption }), ctx));
    };
    for (let i = 0; i < parts.length; i++) {
        const part = parts[i];
        if (part.synthetic === true)
            continue;
        const type = part.type;
        if (type === "text") {
            const text = str(part.text, ITEM_TEXT_MAX);
            if (text)
                textChunks.push(text);
        }
        else if (type === "file") {
            if (images.length < CLI_LIMITS.images) {
                const ref = extractImageRef(part, home, imageRef);
                if (ref)
                    images.push(ref);
            }
        }
        else if (type === "reasoning") {
            const text = str(part.text, ITEM_TEXT_MAX).trim();
            if (!text)
                continue;
            flushText(i, false);
            out.push(buildThinkingItem({ id: `${id}:p${i}`, ts, text }));
        }
        else if (type === "tool" && typeof part.tool === "string" && part.tool.trim()) {
            flushText(i, false);
            const state = isRec(part.state) ? part.state : {};
            const status = state.status === "completed" ? "ok" : state.status === "error" ? "error" : "running";
            const toolOutput = status === "error" ? state.error ?? state.output : state.output;
            rawTools?.set(`${id}:p${i}`, { input: state.input, output: toolOutput });
            out.push(buildToolItem({
                id: `${id}:p${i}`,
                ts,
                name: part.tool.trim(),
                input: state.input,
                status,
                ...(toolOutput !== undefined ? { output: toolOutput } : {}),
            }));
        }
        else if (type === "compaction") {
            flushText(i, false);
            out.push(buildNoticeItem({ id: `${id}:p${i}`, ts, level: "info", text: COMPACT_TEXT }));
        }
    }
    flushText(parts.length, true);
    if (isRec(data.error)) {
        const errData = isRec(data.error.data) ? data.error.data : {};
        const errText = str(errData.message ?? data.error.message ?? data.error.name, CLI_LIMITS.noticeText).trim();
        if (errText)
            out.push(buildNoticeItem({ id: `${id}:err`, ts, level: "error", text: errText }));
    }
    return out;
}
function messageText(parts) {
    const chunks = [];
    for (const part of parts) {
        if (part.type !== "text")
            continue;
        if (part.synthetic === true)
            continue;
        const text = str(part.text, ITEM_TEXT_MAX);
        if (text)
            chunks.push(text);
    }
    return chunks.join("\n\n");
}
export class ZcodeScanner {
    home;
    db;
    options;
    cached = null;
    constructor(home, options = {}) {
        this.home = home;
        this.options = options;
        this.db = new ZcodeDb(home, options);
    }
    /** The wire rows for this machine's ZCode sessions. Live external processes
     * report `liveIn: "desktop"` with `running`/`waiting` only while a turn is
     * active (merely viewed sessions report `idle`), and inactive sessions report
     * `stopped` so NexAgent can resume them. */
    async scan(options = {}) {
        const at = (options.now ?? this.options.now ?? Date.now)();
        if (this.cached && at - this.cached.at < 2000)
            return this.cached.rows;
        const host = this.options.host;
        const rows = this.db
            .scan()
            .slice(0, MAX_SESSIONS)
            .map((row) => {
            const state = row.waiting ? "waiting" : row.running ? "running" : row.opened ? "idle" : "stopped";
            const session = {
                engine: "zcode",
                nativeId: row.id,
                configDir: this.home,
                cwd: row.directory || this.home,
                title: row.title,
                state,
                liveIn: row.opened ? "desktop" : undefined,
                ...(row.timeCreated > 0 ? { createdAt: row.timeCreated } : {}),
                lastActivityAt: row.timeUpdated,
                transcript: "",
                ...(row.pids?.length ? { localProcess: { pids: [...row.pids], ...(row.sharedPid ? { sharedPid: true } : {}) } } : {}),
            };
            if (row.archived && !row.running && !row.waiting)
                session.archived = true;
            if (row.parentId && isCliNativeId(row.parentId))
                session.forkOf = row.parentId;
            if (row.version)
                session.cliVersion = row.version;
            if (row.model)
                session.model = row.model;
            if (row.context)
                session.context = row.context;
            if (row.opened && host) {
                session.sendVia = "host";
                session.route = { via: "host", home: this.home, sessionId: row.id };
            }
            return session;
        });
        this.cached = { at, rows };
        return rows;
    }
    close() {
        this.db.close();
    }
}
/** Exists and is a file, for the bridge's capability probe. */
export async function zcodeHomeExists(home) {
    for (const candidate of [path.join(home, "db", "db.sqlite"), path.join(home, "db.sqlite")]) {
        try {
            if ((await stat(candidate)).isFile())
                return true;
        }
        catch {
            // try next layout
        }
    }
    return false;
}
// ---------------------------------------------------------------------------
// ZCode runtime binary / Desktop bundle discovery
let cachedLaunch = null;
const LAUNCH_CACHE_MS = 60_000;
export function clearZcodeLaunchCache() {
    cachedLaunch = null;
}
export function personalProviderConfigPath(homedir, env) {
    return env.ZCODE_PERSONAL_PROVIDER_CONFIG_FILE?.trim() || path.join(homedir, ".zcode", "v2", "provider_config.json");
}
/** Reads non-secret provider metadata (`access.type`, `api.baseUrl`, `providerName`) from ZCode's `provider_config.json`. */
export function readZcodeProviderMeta(configPath) {
    const result = new Map();
    if (!configPath || !existsSync(configPath))
        return result;
    try {
        const raw = JSON.parse(readFileSync(configPath, "utf8"));
        const root = isRec(raw) ? raw : null;
        const cfg = root && isRec(root.config) ? root.config : null;
        const rules = cfg && isRec(cfg.providerConfigRules) ? cfg.providerConfigRules : null;
        const list = rules && Array.isArray(rules.providerRules) ? rules.providerRules : [];
        for (const entry of list) {
            if (!isRec(entry))
                continue;
            const providerId = typeof entry.providerId === "string" ? entry.providerId.trim() : "";
            if (!providerId)
                continue;
            const providerName = typeof entry.providerName === "string" ? entry.providerName.trim() : undefined;
            const itemCfg = isRec(entry.config) ? entry.config : null;
            const access = itemCfg && isRec(itemCfg.access) ? itemCfg.access : null;
            const api = itemCfg && isRec(itemCfg.api) ? itemCfg.api : null;
            const accessType = access && typeof access.type === "string" ? access.type.trim() : undefined;
            const baseUrl = api && typeof api.baseUrl === "string" ? api.baseUrl.trim() : undefined;
            result.set(providerId, {
                providerId,
                ...(providerName ? { providerName } : {}),
                ...(accessType ? { accessType } : {}),
                ...(baseUrl ? { baseUrl } : {}),
            });
        }
    }
    catch {
        // Best-effort metadata only; never block model discovery on malformed config.
    }
    return result;
}
function personalProviderConfig(homedir, env) {
    return personalProviderConfigPath(homedir, env);
}
/** Picks the newest ZCode runtime-refreshed `zcode-builtin.json` under `~/.zcode/v2/runtime/provider` (e.g. `3.16.3`),
 * falling back to the app bundle's copy when absent. */
function resolveBuiltinProviderConfig(bundled, homedir, env) {
    const explicit = env.ZCODE_BUILTIN_PROVIDER_CONFIG_FILE?.trim();
    if (explicit && existsSync(explicit))
        return explicit;
    const runtimeRoot = path.join(path.dirname(personalProviderConfig(homedir, env)), "runtime", "provider");
    let bestPath = null;
    let bestMtime = -1;
    const walk = (dir, depth) => {
        let entries;
        try {
            entries = readdirSync(dir);
        }
        catch {
            return;
        }
        for (const name of entries) {
            if (depth === 0 && name === "bundled")
                continue;
            const full = path.join(dir, name);
            if (name === "zcode-builtin.json") {
                try {
                    const st = statSync(full);
                    if (st.isFile() && st.mtimeMs > bestMtime) {
                        bestMtime = st.mtimeMs;
                        bestPath = full;
                    }
                }
                catch {
                    // ignore transient file
                }
                continue;
            }
            if (depth < 3)
                walk(full, depth + 1);
        }
    };
    walk(runtimeRoot, 0);
    if (bestPath)
        return bestPath;
    return existsSync(bundled) ? bundled : null;
}
function desktopBundleSpec(resourcesDir, executableCandidate, homedir, env, version) {
    const entry = path.join(resourcesDir, "glm", "zcode.cjs");
    if (!existsSync(entry))
        return null;
    const bundled = path.join(resourcesDir, "config", "provider", "zcode-builtin.json");
    const builtin = resolveBuiltinProviderConfig(bundled, homedir, env);
    const asarModules = path.join(resourcesDir, "app.asar", "node_modules");
    const command = executableCandidate && existsSync(executableCandidate) ? executableCandidate : process.execPath;
    const launchEnv = {
        ELECTRON_RUN_AS_NODE: "1",
    };
    // zcode.cjs requires builtin and personal provider config paths to be provided together (or both omitted).
    if (builtin) {
        launchEnv.ZCODE_BUILTIN_PROVIDER_CONFIG_FILE = builtin;
        launchEnv.ZCODE_PERSONAL_PROVIDER_CONFIG_FILE = personalProviderConfig(homedir, env);
        if (existsSync(bundled))
            launchEnv.ZCODE_BUILTIN_PROVIDER_BUNDLED_CONFIG_FILE = bundled;
    }
    if (existsSync(asarModules)) {
        launchEnv.NODE_PATH = env.NODE_PATH ? `${asarModules}${path.delimiter}${env.NODE_PATH}` : asarModules;
    }
    return { command, argsPrefix: [entry], env: launchEnv, version };
}
function queryRegUninstall(root) {
    return new Promise((resolve) => {
        execFile("reg.exe", ["query", root, "/s"], { timeout: REG_TIMEOUT_MS, maxBuffer: 8 * 1024 * 1024, windowsHide: true }, (error, stdout) => {
            if (error || !stdout) {
                resolve([]);
                return;
            }
            const found = [];
            for (const block of stdout.split(/\r?\n\r?\n+/)) {
                const display = /^\s*DisplayName\s+REG_\w+\s+(.+)$/im.exec(block)?.[1]?.trim() ?? "";
                if (!/^ZCode(?:\b|\s|$)/i.test(display))
                    continue;
                const version = /^\s*DisplayVersion\s+REG_\w+\s+(.+)$/im.exec(block)?.[1]?.trim() || null;
                let dir = /^\s*InstallLocation\s+REG_\w+\s+(.+)$/im.exec(block)?.[1]?.trim().replace(/^"|"$/g, "") ?? "";
                if (!dir) {
                    const uninstall = /^\s*UninstallString\s+REG_\w+\s+"?([^"\r\n]+?\.exe)"?/im.exec(block)?.[1]?.trim();
                    if (uninstall)
                        dir = path.dirname(uninstall);
                }
                if (dir)
                    found.push({ dir, version });
            }
            resolve(found);
        });
    });
}
/** Locates ZCode (`app-server` runnable): explicit env override, standalone CLI
 * on PATH, or ZCode Desktop's bundled `resources/glm/zcode.cjs`. */
export async function resolveZcodeLaunch(options = {}) {
    const platform = options.platform ?? process.platform;
    const env = options.env ?? process.env;
    const homedir = options.homedir ?? env.USERPROFILE ?? env.HOME ?? os.homedir();
    // Explicit test/user override (e.g. a node script fixture or standalone binary).
    const override = env.ZCODE_APP_SERVER_BIN?.trim();
    if (override && existsSync(override)) {
        const isScript = /\.(?:[cm]?js)$/i.test(override);
        return {
            command: isScript ? process.execPath : override,
            argsPrefix: isScript ? [override] : [],
            env: {
                ...(isScript ? { ELECTRON_RUN_AS_NODE: "1" } : {}),
                ...(env.ZCODE_BUILTIN_PROVIDER_CONFIG_FILE?.trim()
                    ? { ZCODE_PERSONAL_PROVIDER_CONFIG_FILE: personalProviderConfig(homedir, env) }
                    : {}),
            },
            version: null,
        };
    }
    const cacheKey = `${platform}\0${homedir}\0${env.LOCALAPPDATA ?? ""}\0${env.ProgramFiles ?? ""}`;
    if (!options.resolveCli && cachedLaunch && cachedLaunch.key === cacheKey && cachedLaunch.until > Date.now()) {
        return cachedLaunch.result;
    }
    let found = null;
    const findCli = options.resolveCli ?? ((engine) => resolveCli(engine, { platform, env }));
    const cli = await findCli("zcode").catch(() => null);
    if (cli) {
        const isScript = /\.(?:[cm]?js)$/i.test(cli);
        found = {
            command: isScript ? process.execPath : cli,
            argsPrefix: isScript ? [cli] : [],
            env: {
                ...(isScript ? { ELECTRON_RUN_AS_NODE: "1" } : {}),
                ...(env.ZCODE_BUILTIN_PROVIDER_CONFIG_FILE?.trim()
                    ? { ZCODE_PERSONAL_PROVIDER_CONFIG_FILE: personalProviderConfig(homedir, env) }
                    : {}),
            },
            version: null,
        };
    }
    if (!found && platform === "win32") {
        const candidates = [];
        for (const root of [
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
            "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
            "HKLM\\Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ]) {
            const hits = await queryRegUninstall(root);
            candidates.push(...hits);
        }
        for (const base of [
            env.LOCALAPPDATA ? path.join(env.LOCALAPPDATA, "Programs", "ZCode") : "",
            env.ProgramFiles ? path.join(env.ProgramFiles, "ZCode") : "",
            env["ProgramFiles(x86)"] ? path.join(env["ProgramFiles(x86)"], "ZCode") : "",
        ]) {
            if (base)
                candidates.push({ dir: base, version: null });
        }
        for (const { dir, version } of candidates) {
            const spec = desktopBundleSpec(path.join(dir, "resources"), path.join(dir, "ZCode.exe"), homedir, env, version);
            if (spec) {
                found = spec;
                break;
            }
        }
    }
    else if (!found && platform === "darwin") {
        for (const app of ["/Applications/ZCode.app", path.join(homedir, "Applications", "ZCode.app")]) {
            // Prefer ZCode Helper (LSUIElement=1) over Contents/MacOS/ZCode so background app-server / skills
            // spawns do not add repeated ZCode icons to the macOS Dock.
            const helper = path.join(app, "Contents", "Frameworks", "ZCode Helper.app", "Contents", "MacOS", "ZCode Helper");
            const executable = existsSync(helper) ? helper : path.join(app, "Contents", "MacOS", "ZCode");
            const spec = desktopBundleSpec(path.join(app, "Contents", "Resources"), executable, homedir, env, null);
            if (spec) {
                found = spec;
                break;
            }
        }
    }
    else if (!found) {
        for (const base of [path.join(homedir, ".local", "share", "ZCode"), "/opt/ZCode", "/usr/lib/zcode"]) {
            const spec = desktopBundleSpec(path.join(base, "resources"), path.join(base, "zcode"), homedir, env, null);
            if (spec) {
                found = spec;
                break;
            }
        }
    }
    if (!options.resolveCli) {
        cachedLaunch = { key: cacheKey, result: found, until: Date.now() + LAUNCH_CACHE_MS };
    }
    return found;
}
export const ZCODE_ENGINE = "zcode";
