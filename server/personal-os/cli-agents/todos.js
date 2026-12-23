// NexAgent read-only `nex todo` Core service.
// Bridges device-forwarded `cli.todo.call` RPCs from live NexBot-launched CLI
// sessions to the user's workspace TodoModule (`list` / `show`). The same
// channel answers `nex linux command` (`linux.command`): a one-time install
// command that pairs a Linux server, which the session then runs over SSH.
import { ITEM_TEXT_MAX } from "../../../shared/cli-agents.ts";
import { formatNativeChannelHint, resolveNativeChannelContext } from "../channel-tasks.ts";
import { todayForTodos } from "../todos.ts";
const DEFAULT_LIMIT = 50;
const MAX_LIMIT = 200;
const LIST_DESC_PREVIEW_MAX = 100;
const LIST_RESULT_MAX = 1000;
const SHOW_LOG_LIMIT = 20;
const VALID_STATUS_FILTERS = new Set(["open", "all", "todo", "running", "review", "done"]);
const STATUS_LABEL = {
    todo: "待处理",
    running: "执行中",
    review: "待确认",
    done: "已完成",
};
const STATUS_RANK = {
    review: 0,
    running: 1,
    todo: 2,
    done: 3,
};
const PRIORITY_RANK = {
    高: 0,
    普通: 1,
    低: 2,
};
function isValidIsoDate(value) {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(value))
        return false;
    if (Number(value.slice(0, 4)) < 1900)
        return false;
    return new Date(`${value}T12:00:00Z`).toISOString().slice(0, 10) === value;
}
function clipText(value, max) {
    if (value.length <= max)
        return value;
    return `${value.slice(0, Math.max(0, max - 1)).trimEnd()}…`;
}
function singleLinePreview(value, max) {
    const flat = value.replace(/\s+/g, " ").trim();
    if (!flat)
        return "";
    return clipText(flat, max);
}
function formatDateTag(item, overdue) {
    if (!item.date)
        return "无日期";
    return overdue ? `逾期 ${item.date}` : item.date;
}
function compareTodos(a, b) {
    const aDone = a.item.status === "done";
    const bDone = b.item.status === "done";
    if (aDone !== bDone)
        return aDone ? 1 : -1;
    if (aDone && bDone)
        return b.item.updatedAt - a.item.updatedAt || b.item.createdAt - a.item.createdAt;
    if (a.overdue !== b.overdue)
        return a.overdue ? -1 : 1;
    const aDate = a.item.date || "9999-99-99";
    const bDate = b.item.date || "9999-99-99";
    if (aDate !== bDate)
        return aDate.localeCompare(bDate);
    const aPrio = PRIORITY_RANK[a.item.priority] ?? 9;
    const bPrio = PRIORITY_RANK[b.item.priority] ?? 9;
    if (aPrio !== bPrio)
        return aPrio - bPrio;
    const aStatus = STATUS_RANK[a.item.status] ?? 9;
    const bStatus = STATUS_RANK[b.item.status] ?? 9;
    if (aStatus !== bStatus)
        return aStatus - bStatus;
    return b.item.updatedAt - a.item.updatedAt || b.item.createdAt - a.item.createdAt;
}
export class CliTodoService {
    store;
    todos;
    unsubCall;
    today;
    linuxCommand;
    constructor(hub, store, todos, options = {}) {
        this.store = store;
        this.todos = todos;
        this.today = options.today ?? todayForTodos;
        this.linuxCommand = options.linuxCommand;
        this.unsubCall = hub.onTodoCall((deviceId, ref, command, args) => this.handle(deviceId, ref, command, args));
    }
    close() {
        this.unsubCall();
    }
    botNameMap() {
        const map = new Map();
        for (const row of this.store.all("SELECT id, name FROM bots WHERE workspace_id=?", this.store.workspace)) {
            const botId = String(row.id);
            const name = typeof row.name === "string" && row.name.trim() ? row.name.trim() : botId;
            map.set(botId, name);
        }
        return map;
    }
    enrich(item, botNames, today) {
        const ownerName = item.owner === "me" ? "我" : (botNames.get(item.owner) ?? item.owner);
        const overdue = item.status !== "done" && Boolean(item.date) && item.date < today;
        return { item, ownerName, overdue };
    }
    handle = async (_deviceId, _ref, command, args) => {
        try {
            switch (command) {
                case "list":
                    return this.handleList(args);
                case "show":
                case "get":
                    return this.handleShow(args);
                case "linux.command": {
                    if (!this.linuxCommand)
                        return { ok: false, error: "Core 暂不支持接入 Linux 机器" };
                    const pairing = this.linuxCommand();
                    return { ok: true, text: pairing.command, data: { command: pairing.command, expiresAt: pairing.expiresAt } };
                }
                default:
                    return { ok: false, error: `未知待办子命令: ${command}` };
            }
        }
        catch (error) {
            return {
                ok: false,
                error: error instanceof Error ? error.message : "待办命令执行失败",
            };
        }
    };
    handleList(args) {
        const rawStatus = typeof args.status === "string" && args.status.trim() ? args.status.trim().toLowerCase() : "open";
        if (!VALID_STATUS_FILTERS.has(rawStatus)) {
            return { ok: false, error: "状态无效，可选：open、all、todo、running、review、done" };
        }
        const rawDate = typeof args.date === "string" ? args.date.trim() : "";
        const dateFilter = rawDate.toLowerCase();
        if (dateFilter &&
            dateFilter !== "today" &&
            dateFilter !== "overdue" &&
            dateFilter !== "undated" &&
            !isValidIsoDate(rawDate)) {
            return { ok: false, error: "日期筛选无效，请使用 YYYY-MM-DD、today、overdue 或 undated" };
        }
        const ownerFilter = typeof args.owner === "string" ? args.owner.trim() : "";
        const queryFilter = typeof args.query === "string" ? args.query.trim() : "";
        let limit = DEFAULT_LIMIT;
        if (args.limit !== undefined) {
            const parsedLimit = typeof args.limit === "number" ? args.limit : Number(args.limit);
            if (!Number.isFinite(parsedLimit) || !Number.isInteger(parsedLimit) || parsedLimit < 1) {
                return { ok: false, error: "--limit 须为正整数" };
            }
            limit = Math.min(MAX_LIMIT, parsedLimit);
        }
        const today = this.today();
        const botNames = this.botNameMap();
        const all = this.todos.list().map((item) => this.enrich(item, botNames, today));
        const counts = {
            open: 0,
            todo: 0,
            running: 0,
            review: 0,
            done: 0,
            overdue: 0,
            dueToday: 0,
            undated: 0,
        };
        for (const entry of all) {
            counts[entry.item.status] += 1;
            if (entry.item.status !== "done") {
                counts.open += 1;
                if (entry.overdue)
                    counts.overdue += 1;
                else if (entry.item.date === today)
                    counts.dueToday += 1;
                else if (!entry.item.date)
                    counts.undated += 1;
            }
        }
        const ownerLower = ownerFilter.toLowerCase();
        const queryLower = queryFilter.toLowerCase();
        const matched = all.filter((entry) => {
            const { item, ownerName, overdue } = entry;
            if (rawStatus === "open") {
                if (item.status === "done")
                    return false;
            }
            else if (rawStatus !== "all") {
                if (item.status !== rawStatus)
                    return false;
            }
            if (ownerFilter) {
                if (ownerLower === "me" || ownerFilter === "我") {
                    if (item.owner !== "me")
                        return false;
                }
                else if (item.owner !== ownerFilter && ownerName.toLowerCase() !== ownerLower) {
                    return false;
                }
            }
            if (dateFilter === "today") {
                if (item.date !== today)
                    return false;
            }
            else if (dateFilter === "overdue") {
                if (!overdue)
                    return false;
            }
            else if (dateFilter === "undated") {
                if (item.date !== "")
                    return false;
            }
            else if (rawDate) {
                if (item.date !== rawDate)
                    return false;
            }
            if (queryLower) {
                const haystack = [
                    item.id,
                    item.title,
                    item.description,
                    item.owner,
                    ownerName,
                    ...item.steps.map((s) => s.text),
                ]
                    .join("\n")
                    .toLowerCase();
                if (!haystack.includes(queryLower))
                    return false;
            }
            return true;
        });
        matched.sort(compareTodos);
        const shown = matched.slice(0, limit);
        const truncated = matched.length > shown.length;
        const summaryParts = [];
        if (counts.todo)
            summaryParts.push(`待处理 ${counts.todo}`);
        if (counts.running)
            summaryParts.push(`执行中 ${counts.running}`);
        if (counts.review)
            summaryParts.push(`待确认 ${counts.review}`);
        if (counts.done)
            summaryParts.push(`已完成 ${counts.done}`);
        if (counts.overdue)
            summaryParts.push(`逾期 ${counts.overdue}`);
        let text;
        if (all.length === 0) {
            text = "暂无待办。";
        }
        else if (shown.length === 0) {
            if (rawStatus === "open" && !ownerFilter && !dateFilter && !queryFilter && counts.done > 0) {
                text = `暂无未完成待办（另有 ${counts.done} 条已完成，可用 nex todo list --status all 查看）。`;
            }
            else {
                text = `没有符合条件的待办（当前共 ${all.length} 条，未完成 ${counts.open} 条）。`;
            }
        }
        else {
            const header = `待办（未完成 ${counts.open} / 共 ${all.length}，今日 ${today}${summaryParts.length ? `；${summaryParts.join("、")}` : ""}）`;
            const lines = [header];
            for (const { item, ownerName, overdue } of shown) {
                const stepTotal = item.steps.length;
                const stepDone = item.steps.filter((s) => s.done).length;
                const stepSuffix = stepTotal > 0 ? `  (步骤 ${stepDone}/${stepTotal})` : "";
                const attachCount = item.attachments?.length ?? 0;
                const attachSuffix = attachCount > 0 ? `  (附件 ${attachCount})` : "";
                lines.push(`- [${STATUS_LABEL[item.status]}][${item.priority}][${formatDateTag(item, overdue)}][${ownerName}] ${item.id}  ${item.title}${stepSuffix}${attachSuffix}`);
                const preview = singleLinePreview(item.description, LIST_DESC_PREVIEW_MAX);
                if (preview)
                    lines.push(`  备注：${preview}`);
            }
            if (truncated) {
                lines.push(`（仅显示前 ${shown.length} 条，共匹配 ${matched.length} 条，可加 --limit 或筛选条件）`);
            }
            if (rawStatus === "open" && counts.done > 0) {
                lines.push(`（另有 ${counts.done} 条已完成待办，可用 --status all 查看；查看单条详情请用 nex todo show <id>）`);
            }
            else {
                lines.push("（查看单条详情请用 nex todo show <id>）");
            }
            text = clipText(lines.join("\n"), ITEM_TEXT_MAX);
        }
        return {
            ok: true,
            text,
            data: {
                today,
                total: all.length,
                filtered: matched.length,
                truncated,
                counts,
                items: shown.map(({ item, ownerName, overdue }) => ({
                    id: item.id,
                    title: item.title,
                    description: item.description,
                    owner: item.owner,
                    ownerName,
                    date: item.date,
                    overdue,
                    priority: item.priority,
                    status: item.status,
                    version: item.version,
                    stepsDone: item.steps.filter((s) => s.done).length,
                    stepsTotal: item.steps.length,
                    steps: item.steps,
                    taskId: item.taskId,
                    taskStatus: item.taskStatus,
                    result: clipText(item.result, LIST_RESULT_MAX),
                    createdAt: item.createdAt,
                    updatedAt: item.updatedAt,
                })),
            },
        };
    }
    handleShow(args) {
        const todoId = typeof args.todoId === "string" && args.todoId.trim()
            ? args.todoId.trim()
            : typeof args.id === "string" && args.id.trim()
                ? args.id.trim()
                : "";
        if (!todoId) {
            return { ok: false, error: "缺少待办 ID，用法: nex todo show <id>" };
        }
        const item = this.todos.get(todoId);
        const today = this.today();
        const botNames = this.botNameMap();
        const { ownerName, overdue } = this.enrich(item, botNames, today);
        const sourceChannel = resolveNativeChannelContext(this.store, { todoId: item.id });
        const lines = [
            `待办：${item.title}`,
            `ID：${item.id}  版本：v${item.version}`,
            `状态：${STATUS_LABEL[item.status]}（${item.status}）  优先级：${item.priority}`,
            `日期：${item.date ? `${item.date}${overdue ? "（已逾期）" : ""}` : "无日期"}  负责人：${ownerName}（${item.owner}）`,
        ];
        if (sourceChannel) {
            lines.push(formatNativeChannelHint(sourceChannel));
        }
        if (item.taskId) {
            lines.push(`关联任务：${item.taskId}${item.taskStatus ? `（${item.taskStatus}）` : ""}`);
        }
        if (item.description.trim()) {
            lines.push("详情：", item.description.trim());
        }
        if (item.steps.length > 0) {
            const doneCount = item.steps.filter((s) => s.done).length;
            lines.push(`步骤（${doneCount}/${item.steps.length}）：`);
            for (const step of item.steps) {
                lines.push(`  [${step.done ? "x" : " "}] ${step.text}`);
            }
        }
        if (item.attachments && item.attachments.length > 0) {
            lines.push(`附件（${item.attachments.length}）：`);
            for (const attachment of item.attachments) {
                lines.push(`  - ${attachment.name}（${attachment.mime}，attachmentId: ${attachment.id}）`);
            }
        }
        if (item.result.trim()) {
            lines.push("执行结果：", item.result.trim());
        }
        if (item.log.length > 0) {
            lines.push("最近记录：");
            for (const entry of item.log.slice(0, SHOW_LOG_LIMIT)) {
                lines.push(`  - ${entry}`);
            }
        }
        return {
            ok: true,
            text: clipText(lines.join("\n"), ITEM_TEXT_MAX),
            data: {
                today,
                item: {
                    ...item,
                    ownerName,
                    overdue,
                    ...(sourceChannel ? { sourceChannel } : {}),
                },
            },
        };
    }
}
