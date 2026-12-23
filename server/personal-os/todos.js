import { publicTask } from "./model-errors.ts";
import { createHash, randomUUID } from "node:crypto";
import { canonical, hash, now, optionalText, text, } from "./store.ts";
import { formatNativeChannelHint, resolveNativeChannelContext } from "./channel-tasks.ts";
import { ChatFiles } from "./chat-files.ts";
const ATTACHMENT_URL_RE = /\/api\/attachments\/([A-Za-z0-9_-]{1,100})/g;
const MAX_TODO_ATTACHMENTS = 20;
function normalizeAttachmentId(value) {
    const raw = text(value, 300);
    const match = /\/api\/attachments\/([A-Za-z0-9_-]{1,100})(?:[?#].*)?$/.exec(raw);
    const fileId = match ? match[1] : raw;
    if (!/^[A-Za-z0-9_-]{1,100}$/.test(fileId))
        throw new Error("附件 ID 无效");
    return fileId;
}
function extractAttachmentIdsFromText(value) {
    const ids = [];
    const seen = new Set();
    for (const match of value.matchAll(ATTACHMENT_URL_RE)) {
        const fileId = match[1];
        if (fileId && !seen.has(fileId)) {
            seen.add(fileId);
            ids.push(fileId);
        }
    }
    return ids;
}
export class TodoConflict extends Error {
    status = 409;
}
// The workspace calendar uses China time even when Core runs in another timezone.
const todoDateFormat = new Intl.DateTimeFormat("en-CA", {
    timeZone: "Asia/Shanghai", year: "numeric", month: "2-digit", day: "2-digit",
});
export const todayForTodos = (at = new Date()) => todoDateFormat.format(at);
export class TodoModule {
    store;
    agents;
    jobs;
    constructor(store, agents, jobs) {
        this.store = store;
        this.agents = agents;
        this.jobs = jobs;
    }
    row(todoId) {
        const row = this.store.get("SELECT * FROM todos WHERE id=? AND workspace_id=? AND owner_user_id=? AND deleted_at IS NULL", todoId, this.store.workspace, this.store.owner);
        if (!row)
            throw new Error("待办不存在或已删除");
        return row;
    }
    checked(data) {
        const row = this.row(text(data.id, 100));
        if (!Number.isSafeInteger(data.version) || row.version !== data.version)
            throw new TodoConflict("待办已在其他设备更新，请刷新后重试");
        return row;
    }
    event(todoId, label) {
        this.store.insert("todo_events", {
            todo_id: todoId,
            label,
            created_at: now(),
        });
    }
    /**
     * A notice Core raises for the owner (memory health, docs/plans/memory-v2.md section 7): a high-priority, undated todo of
     * the owner's own, which every client already shows. Returns its id.
     */
    notice(title, description) {
        const todoId = randomUUID();
        this.store.transaction(() => {
            this.store.insert("todos", {
                id: todoId,
                ...this.store.scope(),
                title: text(title, 120),
                description: optionalText(description, 4000),
                bot_id: null,
                due_date: "",
                undated: 1,
                priority: "高",
                status: "todo",
                steps_json: "[]",
                created_at: now(),
                updated_at: now(),
            });
            this.event(todoId, "NexBot 提醒");
            this.store.audit("todo.notice", "todo", todoId, {});
        });
        this.agents.runtime.changed();
        return todoId;
    }
    attachmentsFor(todoId) {
        return this.store
            .all(`SELECT a.id, a.name, a.mime, a.size
         FROM todo_attachments ta
         JOIN chat_attachments a ON a.id = ta.attachment_id
         WHERE ta.todo_id = ?
         ORDER BY ta.sort_order ASC, ta.created_at ASC`, todoId)
            .map((a) => {
            const fileId = String(a.id);
            const mime = String(a.mime);
            const url = `/api/attachments/${fileId}`;
            return {
                id: fileId,
                name: String(a.name),
                mime,
                size: Number(a.size),
                url,
                previewUrl: mime.startsWith("image/") ? `${url}?preview=1&compact=1` : `${url}?preview=1`,
            };
        });
    }
    inferToolAttachmentIds(call, description) {
        const botId = call.bot_id ? String(call.bot_id) : undefined;
        const candidates = [];
        const pushAll = (ids) => {
            for (const fileId of ids)
                if (!candidates.includes(fileId))
                    candidates.push(fileId);
        };
        pushAll(extractAttachmentIdsFromText(description));
        if (call.task_id) {
            const taskMessages = this.store.all("SELECT content FROM visible_agent_messages WHERE task_id=? AND role='user' ORDER BY seq ASC", call.task_id);
            for (const m of taskMessages)
                pushAll(extractAttachmentIdsFromText(String(m.content ?? "")));
            if (!candidates.length) {
                const transcriptRows = this.store.all("SELECT content FROM transcript WHERE task_id=? AND (role='user' OR (role='assistant' AND source_key LIKE 'attachment:%')) ORDER BY created_at ASC, rowid ASC", call.task_id);
                for (const row of transcriptRows)
                    pushAll(extractAttachmentIdsFromText(String(row.content ?? "")));
            }
            if (!candidates.length) {
                const quotedFeishu = this.store.get("SELECT app_id, chat_id, parent_id FROM personal_feishu_messages WHERE task_id=? AND parent_id IS NOT NULL LIMIT 1", call.task_id);
                if (quotedFeishu?.parent_id) {
                    const parentRow = this.store.get("SELECT task_id FROM personal_feishu_messages WHERE app_id=? AND chat_id=? AND message_id=? AND task_id IS NOT NULL LIMIT 1", quotedFeishu.app_id, quotedFeishu.chat_id, quotedFeishu.parent_id);
                    if (parentRow?.task_id) {
                        const parentMsgs = this.store.all("SELECT content FROM visible_agent_messages WHERE task_id=? AND role='user' ORDER BY seq ASC", parentRow.task_id);
                        for (const m of parentMsgs)
                            pushAll(extractAttachmentIdsFromText(String(m.content ?? "")));
                    }
                }
            }
        }
        // Belt-and-suspenders for multi-message Feishu turns (e.g. user sends an image then asks to save a todo).
        if (!candidates.length && call.conversation_id) {
            const isFeishuConv = !!this.store.get("SELECT 1 FROM personal_feishu_messages WHERE conversation_id=? LIMIT 1", call.conversation_id);
            if (isFeishuConv) {
                const recentUsers = this.store.all("SELECT content FROM visible_agent_messages WHERE conversation_id=? AND role='user' AND created_at>=? ORDER BY seq DESC LIMIT 5", call.conversation_id, now() - 5 * 60_000);
                for (const m of recentUsers) {
                    const found = extractAttachmentIdsFromText(String(m.content ?? ""));
                    if (found.length) {
                        pushAll(found);
                        break;
                    }
                }
            }
        }
        if (!candidates.length)
            return [];
        const files = new ChatFiles(this.store);
        const valid = [];
        for (const fileId of candidates.slice(0, MAX_TODO_ATTACHMENTS)) {
            try {
                files.authorize(fileId, botId);
                valid.push(fileId);
            }
            catch {
                // Best-effort fallback never fails todo creation on unauthorized/stale IDs.
            }
        }
        return valid;
    }
    view(row) {
        const task = row.task_id
            ? this.store.get("SELECT status,result_summary FROM tasks WHERE id=?", row.task_id)
            : undefined;
        const forgotten = row.task_id &&
            this.store.get("SELECT task_id FROM memory_forgotten_tasks WHERE task_id=?", row.task_id);
        return {
            id: String(row.id),
            title: String(row.title),
            description: String(row.description),
            owner: row.bot_id ? String(row.bot_id) : "me",
            date: row.undated ? "" : String(row.due_date) || todayForTodos(),
            priority: String(row.priority),
            status: row.status,
            version: Number(row.version),
            steps: JSON.parse(String(row.steps_json)),
            attachments: this.attachmentsFor(String(row.id)),
            taskId: row.task_id ? String(row.task_id) : null,
            taskStatus: task ? String(task.status) : null,
            result: forgotten || !task ? "" : String(publicTask(task).result_summary ?? ""),
            log: this.store
                .all("SELECT label FROM todo_events WHERE todo_id=? ORDER BY id DESC LIMIT 50", row.id)
                .map((e) => String(e.label)),
            createdAt: Number(row.created_at),
            updatedAt: Number(row.updated_at),
        };
    }
    list() {
        return this.store
            .all("SELECT * FROM todos WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NULL ORDER BY created_at DESC", this.store.workspace, this.store.owner)
            .map((row) => this.view(row));
    }
    get(todoId) {
        return this.view(this.row(todoId));
    }
    summary(at = new Date()) {
        const date = todayForTodos(at);
        const scope = [this.store.workspace, this.store.owner];
        const counts = this.store.get(`
      SELECT COALESCE(sum(version),0) todoVersions,
             count(*) FILTER (WHERE deleted_at IS NULL AND status IN ('todo','running') AND undated=0 AND due_date!='' AND due_date<?) overdue,
             count(*) FILTER (WHERE deleted_at IS NULL AND status IN ('todo','running') AND undated=0 AND due_date IN ('',?)) dueToday,
             count(*) FILTER (WHERE deleted_at IS NULL AND status='review') review,
             (SELECT value_json FROM user_preferences WHERE key='todo.dailyPanel') preference
      FROM todos WHERE workspace_id=? AND owner_user_id=?
    `, date, date, ...scope);
        const events = this.store.get(`
      SELECT COALESCE(max(id),0) lastEvent FROM todo_events WHERE todo_id IN
        (SELECT id FROM todos WHERE workspace_id=? AND owner_user_id=?)
    `, ...scope);
        const tasks = this.store.all(`
      SELECT t.id, t.status, t.version, COALESCE(length(t.result_summary),-1) resultLength,
             f.task_id IS NOT NULL forgotten
      FROM tasks t LEFT JOIN memory_forgotten_tasks f ON f.task_id=t.id
      WHERE t.id IN (SELECT task_id FROM todos WHERE workspace_id=? AND owner_user_id=?
                     AND deleted_at IS NULL AND task_id IS NOT NULL)
      ORDER BY t.id
    `, ...scope).map(t => [t.id, t.status, t.version, t.resultLength, t.forgotten]);
        const fingerprint = JSON.stringify([counts.todoVersions, events.lastEvent, tasks]);
        // Thirteen hex digits fit exactly in the JSON number consumed by both clients.
        const rev = Number.parseInt(createHash("sha1").update(fingerprint).digest("hex").slice(0, 13), 16);
        const overdue = Number(counts.overdue), dueToday = Number(counts.dueToday), review = Number(counts.review);
        const total = overdue + dueToday + review;
        const preference = JSON.parse(String(counts.preference ?? "{}"));
        const dailyPanelEnabled = preference.enabled !== false;
        return { date, rev, overdue, dueToday, review, total, attention: overdue + review > 0,
            dailyPanelEnabled, dailyPanel: dailyPanelEnabled && total > 0 && preference.shownOn !== date };
    }
    setDailyPanel(action) {
        if (action !== "shown" && action !== "enable" && action !== "disable")
            throw new Error("未知的每日面板操作");
        const patch = JSON.stringify(action === "shown" ? { shownOn: todayForTodos() } : { enabled: action === "enable" });
        const result = this.store.run(`
      INSERT INTO user_preferences(key,value_json,updated_at)
      VALUES('todo.dailyPanel',json_patch('{"enabled":true,"shownOn":""}',?),?)
      ON CONFLICT(key) DO UPDATE SET value_json=json_patch(value_json,?), version=version+1, updated_at=excluded.updated_at
      WHERE value_json!=json_patch(value_json,?)
    `, patch, now(), patch, patch);
        if (result.changes)
            this.agents.runtime.changed();
        return { ok: true };
    }
    // Broker and the panel share the same records. Saving a note never starts work.
    tool(call, args) {
        if (call.tool_name === "todo.list") {
            return {
                items: this.list().map((item) => {
                    const sourceChannel = resolveNativeChannelContext(this.store, { todoId: item.id });
                    return sourceChannel ? { ...item, sourceChannel } : item;
                }),
            };
        }
        if (call.tool_name !== "todo.save" && call.tool_name !== "todo.delete")
            throw new Error("未知的待办能力");
        return this.store.transaction(() => {
            const receipt = this.store.get("SELECT * FROM todo_tool_receipts WHERE call_id=?", call.id);
            if (receipt) {
                if (receipt.argument_hash !== call.argument_hash)
                    throw new Error("待办调用身份冲突");
                if (call.tool_name === "todo.delete") {
                    const deleted = this.store.get("SELECT id FROM todos WHERE id=? AND workspace_id=? AND owner_user_id=? AND deleted_at IS NOT NULL", receipt.todo_id, this.store.workspace, this.store.owner);
                    if (!deleted)
                        throw new Error("待办不存在或已删除");
                    return { deleted: true, todoId: String(deleted.id) };
                }
                return { saved: true, item: this.get(String(receipt.todo_id)) };
            }
            if (call.tool_name === "todo.delete") {
                const todoId = text(args.todoId, 100);
                this.action({ id: todoId, version: args.expectedVersion, action: "delete" }, this.store.session);
                this.store.insert("todo_tool_receipts", { call_id: call.id, argument_hash: call.argument_hash, todo_id: todoId });
                return { deleted: true, todoId };
            }
            const existing = args.todoId === undefined ? undefined : this.get(text(args.todoId, 100));
            if (!existing && args.status !== undefined && args.status !== "todo")
                throw new Error("标记完成须先 todo.list，再传 todoId、expectedVersion 和 status=done");
            if (args.status !== undefined && args.status !== "todo" && args.status !== "done")
                throw new Error("待办状态只能为 todo（重新打开）或 done（完成）");
            if (!existing && (typeof args.title !== "string" || !args.title.trim()))
                throw new Error("新建待办须传 title；修改或完成已有待办须先 todo.list，再传 todoId 和 expectedVersion");
            if (existing)
                this.checked({ id: existing.id, version: args.expectedVersion });
            const rawAttachmentIds = args.attachmentIds !== undefined ? args.attachmentIds : args.attachment_ids;
            const actorBotId = call.bot_id ? String(call.bot_id) : undefined;
            const statusOnly = existing && args.status !== undefined &&
                !["title", "description", "owner", "date", "priority", "steps", "attachmentIds", "attachment_ids"].some((key) => args[key] !== undefined);
            const resolvedAttachmentIds = rawAttachmentIds !== undefined
                ? rawAttachmentIds
                : !existing
                    ? (() => {
                        const inferred = this.inferToolAttachmentIds(call, typeof args.description === "string" ? args.description : "");
                        return inferred.length ? inferred : undefined;
                    })()
                    : undefined;
            let item = statusOnly ? existing : this.save({
                id: existing?.id ?? `tool:${call.id}`,
                version: existing ? args.expectedVersion : 0,
                title: args.title ?? existing?.title,
                description: args.description ?? existing?.description ?? "",
                owner: args.owner ?? existing?.owner ?? "me",
                date: args.date,
                priority: args.priority ?? existing?.priority ?? "普通",
                steps: args.steps ?? existing?.steps ?? [],
                ...(resolvedAttachmentIds !== undefined ? { attachmentIds: resolvedAttachmentIds } : {}),
            }, actorBotId);
            if (args.status !== undefined && args.status !== item.status) {
                item = this.action({ id: item.id, version: item.version,
                    action: args.status === "done" ? "complete" : "reopen" }, this.store.session);
            }
            this.store.insert("todo_tool_receipts", { call_id: call.id, argument_hash: call.argument_hash, todo_id: item.id });
            return { saved: true, item };
        });
    }
    save(data, actorBotId) {
        const todoId = text(data.id, 100), title = text(data.title, 120), description = optionalText(data.description, 4000), date = data.date === null ? null : optionalText(data.date, 10), owner = text(data.owner, 100), priority = text(data.priority, 10);
        let attachmentIds;
        if (data.attachmentIds !== undefined) {
            if (!Array.isArray(data.attachmentIds) || data.attachmentIds.length > MAX_TODO_ATTACHMENTS)
                throw new Error("附件列表无效");
            const seen = new Set();
            attachmentIds = [];
            for (const entry of data.attachmentIds) {
                const fileId = normalizeAttachmentId(entry);
                if (!seen.has(fileId)) {
                    seen.add(fileId);
                    attachmentIds.push(fileId);
                }
            }
        }
        if (date &&
            (!/^\d{4}-\d{2}-\d{2}$/.test(date) ||
                Number(date.slice(0, 4)) < 1900 ||
                new Date(`${date}T12:00:00Z`).toISOString().slice(0, 10) !== date))
            throw new Error("截止日期无效");
        if (!["高", "普通", "低"].includes(priority))
            throw new Error("优先级无效");
        if (owner !== "me" &&
            !this.store.get("SELECT id FROM bots WHERE id=? AND workspace_id=? AND status='active'", owner, this.store.workspace))
            throw new Error("请选择可用的 Agent");
        if (!Array.isArray(data.steps) ||
            data.steps.length > 50 ||
            data.steps.some((s) => !s ||
                typeof s !== "object" ||
                typeof s.done !== "boolean" ||
                typeof s.text !== "string" ||
                !s.text.trim() ||
                s.text.length > 300))
            throw new Error("步骤无效");
        const steps = JSON.stringify(data.steps.map((s) => ({ text: s.text.trim(), done: s.done }))), bot = owner === "me" ? null : owner;
        this.store.transaction(() => {
            const existing = this.store.get("SELECT id FROM todos WHERE id=?", todoId);
            if (existing) {
                const row = this.checked(data);
                if (row.status === "running" && row.task_id)
                    throw new TodoConflict("请先停止执行，再编辑待办");
                const undated = date === null || (!date && row.undated === 1);
                const dueDate = data.date === undefined ? row.due_date : (undated ? "" : date || todayForTodos());
                this.store.run("UPDATE todos SET title=?,description=?,bot_id=?,due_date=?,undated=?,priority=?,steps_json=?,task_id=CASE WHEN bot_id IS NOT ? THEN NULL ELSE task_id END,status=CASE WHEN bot_id IS NOT ? AND status IN ('review','running') THEN 'todo' ELSE status END,version=version+1,updated_at=? WHERE id=?", title, description, bot, dueDate, undated ? 1 : 0, priority, steps, bot, bot, now(), todoId);
                this.event(todoId, "你更新了待办");
            }
            else {
                if (data.version !== 0)
                    throw new TodoConflict("待办已变化，请刷新");
                this.store.insert("todos", {
                    id: todoId,
                    ...this.store.scope(),
                    title,
                    description,
                    bot_id: bot,
                    due_date: date === null ? "" : date || todayForTodos(),
                    undated: date === null ? 1 : 0,
                    priority,
                    status: "todo",
                    steps_json: steps,
                    created_at: now(),
                    updated_at: now(),
                });
                this.event(todoId, "你添加了待办");
            }
            if (attachmentIds !== undefined) {
                if (attachmentIds.length > 0) {
                    const files = new ChatFiles(this.store);
                    for (const fileId of attachmentIds) {
                        const alreadyOnTodo = existing && this.store.get("SELECT 1 FROM todo_attachments WHERE todo_id=? AND attachment_id=?", todoId, fileId);
                        if (!alreadyOnTodo)
                            files.authorize(fileId, actorBotId);
                    }
                }
                this.store.run("DELETE FROM todo_attachments WHERE todo_id=?", todoId);
                const linkedAt = now();
                attachmentIds.forEach((attachmentId, index) => {
                    this.store.insert("todo_attachments", {
                        todo_id: todoId,
                        attachment_id: attachmentId,
                        sort_order: index,
                        created_at: linkedAt,
                    });
                });
            }
            this.store.audit("todo.save", "todo", todoId, {});
        });
        this.agents.runtime.changed();
        return this.get(todoId);
    }
    action(data, sessionId) {
        const todoId = text(data.id, 100), action = text(data.action, 20);
        let stopTask, stopJob;
        this.store.transaction(() => {
            if (action === "start") {
                const clientId = text(data.clientId, 100), digest = hash(canonical(data));
                const receipt = this.store.get("SELECT * FROM todo_runs WHERE client_id=?", clientId);
                if (receipt) {
                    if (receipt.todo_id !== todoId || receipt.request_hash !== digest)
                        throw new TodoConflict("执行请求已变化");
                    this.row(todoId);
                    return;
                }
                const row = this.checked(data);
                if (!["todo", "review"].includes(String(row.status)) || !row.bot_id)
                    throw new TodoConflict("请选择 Agent，并确认待办尚未完成");
                const feedback = optionalText(data.feedback, 2000);
                const todo = this.get(todoId);
                const previous = todo.result;
                const steps = JSON.parse(String(row.steps_json))
                    .map((s) => `- [${s.done ? "x" : " "}] ${s.text}`)
                    .join("\n");
                const attachmentLines = (todo.attachments ?? [])
                    .map((a) => `- [${a.name.replace(/[[\]\\]/g, "_")}](${a.url})（attachmentId: ${a.id}；可用 attachment.read 查看，派发 NexAgent 编码任务时传给 cli.send 的 attachmentIds）`)
                    .join("\n");
                const channelCtx = resolveNativeChannelContext(this.store, { todoId });
                const channelHint = channelCtx ? formatNativeChannelHint(channelCtx) : "";
                const prompt = `请完成待办：${row.title}\n\n${row.description}${steps ? "\n\n步骤：\n" + steps : ""}${attachmentLines ? "\n\n附件：\n" + attachmentLines : ""}${channelHint ? "\n\n" + channelHint : ""}${row.due_date ? "\n截止日期：" + row.due_date : ""}${feedback ? "\n\n上一版结果：\n" + previous.slice(0, 12000) + "\n\n修改要求：" + feedback : ""}\n\n完成后提交具体结果，等待用户验收。`;
                // A todo runs as a background job: the main chat stays free, and a busy assistant queues it
                // in its background slots. A revision goes to the todo's own job while it is not stopped.
                const job = this.store.get("SELECT id FROM agent_jobs WHERE todo_id=? AND bot_id=? AND stopped_at IS NULL ORDER BY created_at DESC,rowid DESC LIMIT 1", todoId, row.bot_id);
                const sent = job
                    ? this.jobs.input(String(job.id), feedback ? `修改要求：${feedback}` : prompt, `todo:${clientId}`, feedback ? "direct" : "system", sessionId, true)
                    : this.jobs.start({ botId: String(row.bot_id), title: row.title, prompt, todoId, sourceKey: `todo-job:${clientId}`, sessionId });
                this.store.run("UPDATE todos SET status='running',task_id=?,version=version+1,updated_at=? WHERE id=?", sent.taskId, now(), todoId);
                this.store.run("INSERT OR IGNORE INTO todo_runs(client_id,todo_id,request_hash,task_id) VALUES(?,?,?,?)", clientId, todoId, digest, sent.taskId);
                this.event(todoId, feedback ? "已提交修改要求" : "已交给 AI 执行");
            }
            else {
                const row = this.checked(data);
                if (action === "begin") {
                    if (row.status !== "todo" || row.bot_id)
                        throw new TodoConflict("只能开始自己的未开始待办");
                    this.store.run("UPDATE todos SET status='running',task_id=NULL,version=version+1,updated_at=? WHERE id=?", now(), todoId);
                    this.event(todoId, "你开始处理待办");
                }
                else if (action === "stop") {
                    if (row.status !== "running")
                        throw new TodoConflict("这条待办没有正在执行的任务");
                    const job = row.task_id
                        ? this.store.get("SELECT j.id FROM agent_jobs j JOIN tasks t ON t.conversation_id=j.conversation_id WHERE t.id=? AND j.stopped_at IS NULL", row.task_id)
                        : undefined;
                    if (job)
                        stopJob = String(job.id);
                    else if (row.task_id)
                        stopTask = String(row.task_id);
                    else {
                        this.store.run("UPDATE todos SET status='todo',version=version+1,updated_at=? WHERE id=?", now(), todoId);
                        this.event(todoId, "你暂停了待办");
                    }
                }
                else {
                    if (row.status === "running" && row.task_id)
                        throw new TodoConflict("请先停止执行");
                    if (action === "delete")
                        this.store.run("UPDATE todos SET deleted_at=?,version=version+1 WHERE id=?", now(), todoId);
                    else if (action === "complete" || action === "reopen") {
                        if (action === "reopen" && row.status !== "done")
                            throw new TodoConflict("待办尚未完成");
                        this.store.run("UPDATE todos SET status=?,updated_at=?,version=version+1 WHERE id=?", action === "complete" ? "done" : "todo", now(), todoId);
                        this.event(todoId, action === "complete" ? "你确认完成了待办" : "你重新打开了待办");
                    }
                    else
                        throw new Error("未知的待办操作");
                }
            }
            this.store.audit(`todo.${action}`, "todo", todoId, {});
        });
        if (stopJob)
            this.jobs.stop(stopJob, "用户停止了待办执行");
        if (stopTask)
            this.agents.runtime.cancel(stopTask, "用户停止了待办执行");
        this.agents.runtime.changed();
        return action === "delete" ? { deleted: true } : this.get(todoId);
    }
}
