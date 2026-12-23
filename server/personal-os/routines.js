import { SERVICE_BUSY } from "../../shared/public-errors.ts";
import { MODEL_CONNECTION_FAILURE, publicMessage, publicModelFailure, publicTask } from "./model-errors.ts";
import { id, now, text } from "./store.ts";
export const ROUTINE_MAX_ATTEMPTS = 5;
export const ROUTINE_RETRY_BASE_MS = 15_000;
export const ROUTINE_RETRY_MAX_MS = 240_000;
const RETRYABLE_PUBLIC_FAILURES = new Set([
    MODEL_CONNECTION_FAILURE,
    SERVICE_BUSY,
    "服务响应超时，请稍后重试",
    "请求太频繁，请稍后再试。",
    "网络连接失败，请检查网络后重试",
]);
/** Only strictly read-only tools may have run before an automatic retry; any mutation or dispatch prevents auto-retry. */
const ROUTINE_RETRY_SAFE_READ_TOOLS = new Set([
    "tool.search",
    "memory.search",
    "memory.read",
    "secret.list",
    "agent.directory",
    "todo.list",
    "routine.list",
    "device.inventory",
    "device.info",
    "device.list",
    "device.read",
    "skill.list",
    "skill.read",
    "connector.list",
    "connector.tools",
    "attachment.read",
    "image.models",
    "job.list",
    "cli.list",
    "cli.read",
    "web.fetch",
]);
export function routineRetryDelayMs(attempt) {
    const step = Math.max(0, Math.floor(attempt) - 1);
    return Math.min(ROUTINE_RETRY_BASE_MS * (2 ** step), ROUTINE_RETRY_MAX_MS);
}
export function isRetryableRoutineFailure(rawSummary) {
    const trimmed = rawSummary.trim();
    if (!trimmed)
        return false;
    return RETRYABLE_PUBLIC_FAILURES.has(publicModelFailure(trimmed));
}
function publicOccurrence(row) {
    return (row.status === "failed" || row.status === "retrying") && row.reason
        ? { ...row, reason: publicModelFailure(String(row.reason)) }
        : row;
}
export function nextDaily(time, zone, after) {
    if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(time))
        throw new Error("每日时间须为 HH:mm");
    const format = new Intl.DateTimeFormat("en-CA", { timeZone: zone, year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
    const parts = (at) => Object.fromEntries(format.formatToParts(at).map((p) => [p.type, p.value]));
    const previous = parts(after);
    const previousDate = `${previous.year}-${previous.month}-${previous.day}`;
    // UTC-minute traversal handles skipped DST minutes without inventing a wall
    // time; a repeated minute is not scheduled twice on the same local date.
    for (let at = (Math.floor(after / 60_000) + 1) * 60_000; at <= after + 49 * 3_600_000; at += 60_000) {
        const p = parts(at);
        if (`${p.hour}:${p.minute}` === time && (`${p.year}-${p.month}-${p.day}` !== previousDate || `${previous.hour}:${previous.minute}` < time))
            return at;
    }
    throw new Error("无法计算下一次每日执行时间");
}
export class RoutineModule {
    store;
    agents;
    timer;
    constructor(store, agents) {
        this.store = store;
        this.agents = agents;
        agents.routines = this;
    }
    start() { this.timer = setInterval(() => this.tick(), 5000); this.timer.unref(); this.tick(); }
    close() { clearInterval(this.timer); }
    list() { return this.store.all("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND deleted_at IS NULL ORDER BY created_at DESC"); }
    occurrences() {
        return this.store.all("SELECT o.*,r.bot_id,t.status task_status FROM routine_occurrences o JOIN agent_routines r ON r.id=o.routine_id LEFT JOIN tasks t ON t.id=o.task_id WHERE r.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') ORDER BY o.created_at DESC,o.rowid DESC LIMIT 100").map(publicOccurrence);
    }
    occurrence(occurrenceId) {
        const occurrence = this.store.get("SELECT o.*,r.bot_id,t.status task_status FROM routine_occurrences o JOIN agent_routines r ON r.id=o.routine_id LEFT JOIN tasks t ON t.id=o.task_id WHERE o.id=? AND r.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted')", occurrenceId);
        if (!occurrence || (occurrence.task_id && this.store.get("SELECT task_id FROM memory_forgotten_tasks WHERE task_id=?", occurrence.task_id)))
            throw new Error("执行记录不存在或已遗忘");
        const task = occurrence.task_id ? this.store.get("SELECT id,conversation_id,bot_id,objective,status,result_summary,created_at,ended_at FROM tasks WHERE id=?", occurrence.task_id) ?? null : null;
        const messages = task ? this.store.all("SELECT id,role,content,source_key,created_at FROM transcript WHERE task_id=? ORDER BY created_at,rowid", task.id) : [];
        const steps = task ? this.store.all("SELECT id,tool_name,status,created_at FROM tool_calls WHERE task_id=? AND retention_stage<2 ORDER BY created_at,rowid", task.id).map((call) => ({ ...call, summary: String(call.tool_name), preview: "" })) : [];
        const streaming = task ? this.agents.runtime.workers.get(String(task.id))?.streaming ?? "" : "";
        const attempts = this.store.all("SELECT attempt,task_id,status,error,started_at,finished_at FROM routine_occurrence_attempts WHERE occurrence_id=? ORDER BY attempt", occurrenceId).map((row) => row.status === "failed" && row.error ? { ...row, error: publicModelFailure(String(row.error)) } : row);
        return { occurrence: publicOccurrence(occurrence), task: task && publicTask(task), messages: messages.map(publicMessage).map(({ source_key: _source, ...message }) => message), steps, streaming, attempts };
    }
    tool(call, args) {
        const botId = String(call.bot_id);
        const result = this.store.transaction(() => {
            const receipt = this.store.get("SELECT * FROM routine_tool_receipts WHERE call_id=?", call.id);
            if (receipt) {
                if (receipt.argument_hash !== call.argument_hash)
                    throw new Error("例行任务调用身份冲突");
                if (call.tool_name === "routine.list")
                    return { routines: this.list() };
                const saved = JSON.parse(String(receipt.result_json));
                if (saved.routine && this.store.get("SELECT id FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=? AND deleted_at IS NOT NULL", saved.routine.id))
                    throw new Error("例行任务已删除");
                return saved;
            }
            let value;
            if (call.tool_name === "routine.list")
                value = { routines: this.list() };
            else if (call.tool_name === "routine.save") {
                let runAt = args.runAt;
                if (args.delaySeconds !== undefined) {
                    if (!Number.isSafeInteger(args.delaySeconds) || Number(args.delaySeconds) < 1 || Number(args.delaySeconds) > 365 * 86400 || args.runAt !== undefined)
                        throw new Error("延迟须为 1 秒至 365 天，并且不能同时指定绝对时间");
                    runAt = now() + Number(args.delaySeconds) * 1000;
                }
                const existing = typeof args.routineId === "string" ? this.store.get("SELECT bot_id FROM agent_routines WHERE id=?", text(args.routineId, 100)) : undefined;
                const targetBotId = typeof args.botId === "string" && args.botId.trim() ? text(args.botId, 100) : existing ? String(existing.bot_id) : botId;
                const configured = this.save({ ...args, botId: targetBotId, id: args.routineId ?? `tool:${call.id}`, version: args.expectedVersion, runAt });
                value = { routine: this.store.get("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=?", configured.id), scheduled: true };
            }
            else {
                const routineId = text(args.routineId, 100);
                if (!this.store.get("SELECT id FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=?", routineId))
                    throw new Error("例行任务不存在");
                if (call.tool_name === "routine.delete") {
                    if (!Number.isSafeInteger(args.expectedVersion))
                        throw new Error("请提供定时任务的当前版本");
                    this.remove(routineId, Number(args.expectedVersion));
                    value = { routineId, deleted: true };
                }
                else {
                    if (call.tool_name === "routine.toggle") {
                        if (typeof args.enabled !== "boolean")
                            throw new Error("启用状态无效");
                        this.toggle(routineId, Number(args.expectedVersion), args.enabled);
                    }
                    else if (call.tool_name === "routine.run")
                        this.runNow(routineId, String(call.id));
                    else
                        throw new Error("未知的例行任务能力");
                    value = { routine: this.store.get("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=?", routineId) };
                }
            }
            const receiptValue = value;
            this.store.insert("routine_tool_receipts", { call_id: call.id, argument_hash: call.argument_hash, result_json: JSON.stringify(value), created_at: now() });
            if (call.tool_name === "routine.save" && receiptValue.routine)
                this.store.run("INSERT OR IGNORE INTO routine_origins(routine_id,task_id) VALUES(?,?)", receiptValue.routine.id, call.task_id);
            return value;
        });
        this.agents.runtime.changed();
        return result;
    }
    save(data) {
        const botId = text(data.botId, 100), name = text(data.name, 100), prompt = text(data.prompt, 16_000);
        this.store.requireLocalBot(botId);
        this.agents.ensure(botId);
        const routineId = typeof data.id === "string" ? text(data.id, 100) : id();
        const old = this.store.get("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=?", routineId);
        if (old && (old.bot_id !== botId || old.version !== Number(data.version)))
            throw new Error("例行任务已修改，请刷新");
        if (old && old.deleted_at !== null)
            throw new Error("例行任务已删除");
        const kind = text(data.scheduleKind, 20), zone = text(data.timeZone ?? old?.time_zone ?? Intl.DateTimeFormat().resolvedOptions().timeZone, 100);
        const taskKind = text(data.taskKind ?? old?.task_kind ?? (kind === "once" ? "reminder" : kind === "interval" ? "monitor" : "report"), 20);
        if (!["reminder", "monitor", "report", "action"].includes(taskKind))
            throw new Error("任务类型无效");
        new Intl.DateTimeFormat("en", { timeZone: zone });
        const interval = kind === "interval" ? Number(data.intervalMinutes) * 60_000 : null;
        if (interval !== null && (!Number.isSafeInteger(interval) || interval < 300_000 || interval > 365 * 86_400_000))
            throw new Error("间隔须为 5 分钟至 365 天");
        const localTime = kind === "daily" ? text(data.localTime, 5) : null;
        const runAt = kind === "once" ? Number(data.runAt ?? old?.run_at ?? old?.next_due_at) : null;
        const timingChanged = !old || old.schedule_kind !== kind || old.interval_ms !== interval || old.local_time !== localTime || old.time_zone !== zone || (kind === "once" && old.run_at !== runAt);
        let due = old?.next_due_at ?? null;
        if (kind === "daily") {
            const next = nextDaily(localTime, zone, now());
            if (timingChanged)
                due = next;
        }
        else if (kind === "interval") {
            if (timingChanged)
                due = now() + interval;
        }
        else if (kind === "once") {
            if (timingChanged) {
                if (!Number.isSafeInteger(runAt) || runAt <= now())
                    throw new Error("执行时间须在未来");
                due = runAt;
            }
        }
        else
            throw new Error("不支持的执行计划");
        this.store.transaction(() => {
            if (old) {
                this.store.run("UPDATE agent_routines SET name=?,prompt=?,schedule_kind=?,interval_ms=?,local_time=?,time_zone=?,next_due_at=?,task_kind=?,run_at=?,version=version+1 WHERE id=?", name, prompt, kind, interval, localTime, zone, due, taskKind, runAt, routineId);
                if (timingChanged)
                    this.store.run("UPDATE routine_occurrences SET status='cancelled',reason='计划时间已修改',retry_at=NULL,finished_at=? WHERE routine_id=? AND status IN ('pending','retrying') AND trigger_source='schedule'", now(), routineId);
            }
            else
                this.store.insert("agent_routines", { id: routineId, bot_id: botId, name, prompt, schedule_kind: kind, interval_ms: interval, local_time: localTime, time_zone: zone, enabled: 1, next_due_at: due, task_kind: taskKind, run_at: runAt, created_at: now() });
            this.store.audit("routine.configure", "routine", routineId, { botId, scheduleKind: kind });
        });
        this.agents.runtime.changed();
        return { id: routineId };
    }
    toggle(routineId, version, enabled) {
        this.store.transaction(() => {
            const row = this.store.get("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=? AND version=?", routineId, version);
            if (!row)
                throw new Error("例行任务已修改，请刷新");
            if (row.deleted_at !== null)
                throw new Error("例行任务已删除");
            let due = row.next_due_at;
            if (enabled && (due === null || Number(due) <= now())) {
                if (row.schedule_kind === "once")
                    throw new Error("一次性任务已到期，请重新设置执行时间");
                due = row.schedule_kind === "daily" ? nextDaily(String(row.local_time), String(row.time_zone), now()) : now() + Number(row.interval_ms);
            }
            this.store.run("UPDATE agent_routines SET enabled=?,next_due_at=?,version=version+1 WHERE id=?", enabled ? 1 : 0, due, routineId);
            if (!enabled)
                this.store.run("UPDATE routine_occurrences SET status='cancelled',reason='计划已暂停',retry_at=NULL,finished_at=? WHERE routine_id=? AND status IN ('pending','retrying') AND trigger_source='schedule'", now(), routineId);
            this.store.audit("routine.toggle", "routine", routineId, { enabled });
        });
        this.agents.runtime.changed();
    }
    remove(routineId, version) {
        this.store.transaction(() => {
            const row = this.store.get("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=? AND version=?", routineId, version);
            if (!row)
                throw new Error("例行任务已修改，请刷新");
            if (row.deleted_at !== null)
                throw new Error("例行任务已删除");
            const at = now();
            this.store.run("UPDATE agent_routines SET enabled=0,version=version+1,deleted_at=? WHERE id=?", at, routineId);
            this.store.run("UPDATE routine_occurrences SET status='cancelled',reason='计划已删除',retry_at=NULL,finished_at=? WHERE routine_id=? AND status IN ('pending','retrying')", at, routineId);
            this.store.audit("routine.delete", "routine", routineId, { botId: row.bot_id });
        });
        this.agents.runtime.changed();
    }
    runNow(routineId, clientId) {
        const row = this.store.get("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND id=?", routineId);
        if (!row)
            throw new Error("例行任务不存在");
        if (row.deleted_at !== null)
            throw new Error("例行任务已删除");
        if (!this.store.get("SELECT id FROM bots WHERE id=? AND status='active' AND id NOT IN (SELECT bot_id FROM external_bots)", row.bot_id))
            throw new Error("助手已归档");
        this.store.transaction(() => {
            const occurrenceId = `manual:${routineId}:${text(clientId, 100)}`;
            if (this.store.get("SELECT id FROM routine_occurrences WHERE id=?", occurrenceId))
                return;
            let scheduled = now();
            while (this.store.get("SELECT id FROM routine_occurrences WHERE routine_id=? AND scheduled_at=?", routineId, scheduled))
                scheduled++;
            this.enqueue(row, scheduled, now(), "manual", occurrenceId);
        });
        // HTTP retries reuse the occurrence; manual runs also work on paused plans.
        this.tick();
    }
    hasOnlyRetrySafeToolCalls(taskId) {
        if (this.store.get("SELECT 1 FROM a2a_messages WHERE parent_task_id=? LIMIT 1", taskId))
            return false;
        const calls = this.store.all("SELECT tool_name FROM tool_calls WHERE task_id=?", taskId);
        return calls.every((row) => ROUTINE_RETRY_SAFE_READ_TOOLS.has(String(row.tool_name)));
    }
    /** Settles a routine occurrence when its current task ends; enters exponential backoff on retryable, side-effect-free failures. */
    settleTask(taskId, at = now()) {
        let shouldReport = false;
        let handled = false;
        this.store.transaction(() => {
            const occurrence = this.store.get(`SELECT o.*, r.deleted_at AS routine_deleted_at, b.status AS bot_status
         FROM routine_occurrences o
         JOIN agent_routines r ON r.id=o.routine_id
         JOIN bots b ON b.id=r.bot_id
         WHERE o.task_id=?`, taskId);
            if (!occurrence)
                return;
            handled = true;
            if (occurrence.status !== "running")
                return;
            const task = this.store.get("SELECT * FROM tasks WHERE id=? AND ended_at IS NOT NULL", taskId);
            if (!task)
                return;
            const endedAt = Number(task.ended_at ?? at);
            const rawSummary = String(task.result_summary ?? "").trim();
            const attemptStatus = task.status === "succeeded" ? "succeeded" : task.status === "cancelled" ? "cancelled" : "failed";
            const publicError = attemptStatus === "failed" ? publicModelFailure(rawSummary || "执行失败") : null;
            this.store.run("UPDATE routine_occurrence_attempts SET status=?,error=?,finished_at=? WHERE task_id=?", attemptStatus, publicError, endedAt, taskId);
            if (attemptStatus === "succeeded") {
                this.store.run("UPDATE routine_occurrences SET status='succeeded',retry_at=NULL,reason=NULL,finished_at=? WHERE id=?", endedAt, occurrence.id);
                shouldReport = true;
                return;
            }
            if (attemptStatus === "cancelled") {
                this.store.run("UPDATE routine_occurrences SET status='cancelled',retry_at=NULL,finished_at=? WHERE id=?", endedAt, occurrence.id);
                shouldReport = true;
                return;
            }
            const attempt = Math.max(1, Number(occurrence.attempt || 1));
            const maxAttempts = Math.max(1, Number(occurrence.max_attempts || ROUTINE_MAX_ATTEMPTS));
            const delayMs = routineRetryDelayMs(attempt);
            const retryAt = endedAt + delayMs;
            const withinExpiry = occurrence.expires_at === null || occurrence.expires_at === undefined || retryAt <= Number(occurrence.expires_at);
            const canRetry = task.status === "failed" &&
                occurrence.routine_deleted_at === null &&
                occurrence.bot_status === "active" &&
                attempt < maxAttempts &&
                withinExpiry &&
                isRetryableRoutineFailure(rawSummary) &&
                this.hasOnlyRetrySafeToolCalls(taskId);
            if (canRetry) {
                this.store.run("UPDATE routine_occurrences SET status='retrying',retry_at=?,reason=?,finished_at=NULL WHERE id=?", retryAt, publicError, occurrence.id);
                this.store.audit("routine.retry_scheduled", "routine", String(occurrence.routine_id), {
                    occurrenceId: occurrence.id,
                    taskId,
                    attempt,
                    maxAttempts,
                    delayMs,
                    retryAt,
                    reason: publicError,
                });
                return;
            }
            this.store.run("UPDATE routine_occurrences SET status='failed',retry_at=NULL,reason=?,finished_at=? WHERE id=?", publicError, endedAt, occurrence.id);
            shouldReport = true;
        });
        if (shouldReport)
            this.agents.reportRoutine(taskId);
        return handled;
    }
    enqueue(routine, scheduled, at, trigger, occurrenceId = id()) {
        const grace = routine.task_kind === "reminder" ? 300_000 : routine.task_kind === "monitor" ? Math.min(Number(routine.interval_ms ?? 900_000), 900_000) : routine.task_kind === "report" ? 43_200_000 : 1_800_000;
        this.store.run("INSERT OR IGNORE INTO routine_occurrences(id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,expires_at,attempt,max_attempts,retry_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)", occurrenceId, routine.id, routine.version, scheduled, "pending", at, routine.name, routine.prompt, routine.task_kind, trigger, trigger === "manual" ? null : scheduled + grace, 0, ROUTINE_MAX_ATTEMPTS, null);
    }
    tick(at = now()) {
        if (this.agents.runtime.closing)
            return;
        this.store.transaction(() => {
            for (const routine of this.store.all("SELECT * FROM agent_routines WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND deleted_at IS NULL AND enabled=1 AND next_due_at<=?", at)) {
                let due = Number(routine.next_due_at);
                // Collapse downtime to the latest occurrence, never replay every missed period.
                if (routine.schedule_kind === "interval")
                    due += Math.floor((at - due) / Number(routine.interval_ms)) * Number(routine.interval_ms);
                else if (routine.schedule_kind === "daily") {
                    let candidate = nextDaily(String(routine.local_time), String(routine.time_zone), Math.max(due - 1, at - 49 * 3_600_000));
                    while (candidate <= at) {
                        due = candidate;
                        candidate = nextDaily(String(routine.local_time), String(routine.time_zone), candidate);
                    }
                }
                this.store.run("UPDATE routine_occurrences SET status='skipped',reason='已合并到最新一次执行',retry_at=NULL,finished_at=? WHERE routine_id=? AND status IN ('pending','retrying') AND trigger_source='schedule'", at, routine.id);
                this.enqueue(routine, due, at, "schedule");
                const next = routine.schedule_kind === "once" ? null : routine.schedule_kind === "daily" ? nextDaily(String(routine.local_time), String(routine.time_zone), at) : due + Number(routine.interval_ms);
                this.store.run("UPDATE agent_routines SET next_due_at=?,enabled=? WHERE id=?", next, next === null ? 0 : 1, routine.id);
            }
            this.store.run("UPDATE routine_occurrences SET status='skipped',reason='已超过允许迟到时间',retry_at=NULL,finished_at=? WHERE status='pending' AND expires_at<?", at, at);
            this.store.run("UPDATE routine_occurrences SET status='failed',retry_at=NULL,finished_at=? WHERE status='retrying' AND expires_at<?", at, at);
            for (const expired of this.store.all("SELECT o.id,o.task_id,o.attempt FROM routine_occurrences o JOIN tasks t ON t.id=o.task_id WHERE o.status='running' AND o.expires_at<? AND t.ended_at IS NULL AND NOT EXISTS(SELECT 1 FROM task_runs r WHERE r.task_id=t.id)", at)) {
                if (Number(expired.attempt) > 1) {
                    this.store.run("UPDATE routine_occurrences SET status='failed',retry_at=NULL,finished_at=? WHERE id=?", at, expired.id);
                    this.store.run("UPDATE routine_occurrence_attempts SET status='cancelled',finished_at=? WHERE task_id=?", at, expired.task_id);
                    this.agents.runtime.cancel(String(expired.task_id), "已超过允许重试时间，本次定时任务未完成");
                }
                else {
                    this.store.run("UPDATE routine_occurrences SET status='skipped',reason='已超过允许迟到时间',retry_at=NULL,finished_at=? WHERE id=?", at, expired.id);
                    this.store.run("UPDATE routine_occurrence_attempts SET status='skipped',finished_at=? WHERE task_id=?", at, expired.task_id);
                    this.agents.runtime.cancel(String(expired.task_id), "已超过允许迟到时间，本次定时任务未执行");
                }
            }
            for (const occurrence of this.store.all("SELECT o.task_id FROM routine_occurrences o JOIN tasks t ON t.id=o.task_id WHERE o.status='running' AND t.ended_at IS NOT NULL")) {
                this.settleTask(String(occurrence.task_id), at);
            }
            if (!this.store.config()?.configured)
                return;
            // One background child per assistant; a blocked assistant never occupies another's slot.
            for (const occurrence of this.store.all(`SELECT o.*,r.bot_id FROM routine_occurrences o
         JOIN agent_routines r ON r.id=o.routine_id
         JOIN bots b ON b.id=r.bot_id
         WHERE (o.status='pending' OR (o.status='retrying' AND o.retry_at<=?))
           AND r.deleted_at IS NULL AND b.status='active'
           AND b.id NOT IN (SELECT bot_id FROM external_bots)
         ORDER BY COALESCE(o.retry_at,o.scheduled_at),o.rowid`, at)) {
                if (this.store.get("SELECT t.id FROM tasks t JOIN agent_task_links l ON l.task_id=t.id WHERE l.bot_id=? AND l.origin='routine' AND t.ended_at IS NULL", occurrence.bot_id))
                    continue;
                this.store.db.exec("SAVEPOINT routine_dispatch");
                try {
                    const nextAttempt = Number(occurrence.attempt || 0) + 1;
                    const sourceKey = nextAttempt === 1 ? `routine:${occurrence.id}` : `routine:${occurrence.id}:attempt:${nextAttempt}`;
                    const task = this.agents.startRoutine(String(occurrence.bot_id), String(occurrence.prompt), String(occurrence.name), sourceKey);
                    if (task) {
                        this.store.run("UPDATE routine_occurrences SET status='running',task_id=?,attempt=?,retry_at=NULL,reason=NULL WHERE id=?", task, nextAttempt, occurrence.id);
                        this.store.run("INSERT OR IGNORE INTO routine_occurrence_attempts(occurrence_id,attempt,task_id,status,started_at) VALUES(?,?,?,'running',?)", occurrence.id, nextAttempt, task, at);
                    }
                    this.store.db.exec("RELEASE routine_dispatch");
                }
                catch (error) {
                    this.store.db.exec("ROLLBACK TO routine_dispatch; RELEASE routine_dispatch");
                    this.store.run("UPDATE routine_occurrences SET status='failed',reason=?,retry_at=NULL,finished_at=? WHERE id=?", error instanceof Error ? publicModelFailure(error.message) : "无法派发任务", at, occurrence.id);
                }
            }
        });
        for (const task of this.store.all(`SELECT t.id FROM tasks t
       JOIN agent_task_links l ON l.task_id=t.id
       WHERE l.origin='routine' AND t.ended_at IS NOT NULL
         AND NOT EXISTS(SELECT 1 FROM routine_occurrences o WHERE o.task_id=t.id AND (o.status IN ('pending','running','retrying','skipped') OR (o.status='cancelled' AND t.status!='cancelled')))
         AND NOT EXISTS(SELECT 1 FROM routine_occurrence_attempts a JOIN routine_occurrences o ON o.id=a.occurrence_id WHERE a.task_id=t.id AND (o.task_id!=t.id OR o.status IN ('pending','running','retrying','skipped')))
         AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=t.id)
         AND NOT EXISTS(SELECT 1 FROM agent_messages m WHERE m.task_id=t.id AND (m.source_key='routine-report:'||t.id OR m.source_key LIKE 'answer:%' OR m.source_key LIKE 'error:%'))`))
            this.agents.reportRoutine(String(task.id));
        this.agents.runtime.startRecovered();
        this.agents.runtime.changed();
    }
}
