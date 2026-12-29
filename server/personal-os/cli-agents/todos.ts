// NexAgent `nex todo` Core service.
// Bridges device-forwarded `cli.todo.call` RPCs from live NexBot-launched CLI
// sessions to the user's workspace TodoModule (`list` / `show` / `create` /
// `update` / `done` / `delete`). Delete requires explicit owner confirmation
// via a NexBot approval card (`nexbot:todo:confirm`), matching `nex memory delete`
// and `nex kb delete`. The same channel answers `nex linux command` (`linux.command`):
// a one-time install command that pairs a Linux server, which the session then runs over SSH.
import { cliKey, ITEM_TEXT_MAX, type CliSessionKey, type CliSessionRef } from "../../../shared/cli-agents.ts";
import type { TodoItem, TodoStatus } from "../../../shared/personal-todos.ts";
import { now, type CoreStore } from "../store.ts";
import { formatNativeChannelHint, resolveNativeChannelContext } from "../channel-tasks.ts";
import { todayForTodos, type TodoModule } from "../todos.ts";
import type { CliAgentHub, TodoCallHandler } from "./hub.ts";

const DEFAULT_LIMIT = 50;
const MAX_LIMIT = 200;
const LIST_DESC_PREVIEW_MAX = 100;
const LIST_RESULT_MAX = 1000;
const SHOW_LOG_LIMIT = 20;

const TODO_CONFIRM_PREFIX = "nexbot:todo:";
const TODO_CONFIRM_TOOL = "nexbot:todo:confirm";
const DEFAULT_WAIT_MS = 540_000;
const CONFIRM_TTL_MS = 10 * 60_000;

interface ConfirmWaiter {
  deviceId: string;
  sessionKey: CliSessionKey;
  resolve: (allowed: boolean) => void;
  timer: NodeJS.Timeout;
}

const VALID_STATUS_FILTERS = new Set(["open", "all", "todo", "running", "review", "done"]);
const VALID_TODO_STATUSES = new Set<TodoStatus>(["todo", "running", "review", "done"]);
const VALID_PRIORITIES = new Set(["高", "普通", "低"]);
const STATUS_LABEL: Record<TodoStatus, string> = {
  todo: "待处理",
  running: "执行中",
  review: "待确认",
  done: "已完成",
};
const STATUS_RANK: Record<TodoStatus, number> = {
  review: 0,
  running: 1,
  todo: 2,
  done: 3,
};
const PRIORITY_RANK: Record<string, number> = {
  高: 0,
  普通: 1,
  低: 2,
};

interface EnrichedTodo {
  item: TodoItem;
  ownerName: string;
  overdue: boolean;
}

function isValidIsoDate(value: string): boolean {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return false;
  if (Number(value.slice(0, 4)) < 1900) return false;
  return new Date(`${value}T12:00:00Z`).toISOString().slice(0, 10) === value;
}

function clipText(value: string, max: number): string {
  if (value.length <= max) return value;
  return `${value.slice(0, Math.max(0, max - 1)).trimEnd()}…`;
}

function singleLinePreview(value: string, max: number): string {
  const flat = value.replace(/\s+/g, " ").trim();
  if (!flat) return "";
  return clipText(flat, max);
}

function formatDateTag(item: TodoItem, overdue: boolean): string {
  if (!item.date) return "无日期";
  return overdue ? `逾期 ${item.date}` : item.date;
}

function asStrictInt(value: unknown, fieldName: string): number | undefined {
  if (value === undefined || value === null || value === "") return undefined;
  const parsed = typeof value === "number" ? value : typeof value === "string" ? Number(value.trim()) : Number.NaN;
  if (!Number.isSafeInteger(parsed)) throw new Error(`参数 ${fieldName} 必须为整数`);
  return parsed;
}

function extractTodoId(args: Record<string, unknown>, usage: string): string {
  const raw =
    typeof args.todoId === "string" && args.todoId.trim()
      ? args.todoId.trim()
      : typeof args.id === "string" && args.id.trim()
        ? args.id.trim()
        : "";
  if (!raw || raw.length > 100) {
    throw new Error(usage);
  }
  return raw;
}

function parseDateInput(raw: unknown, today: string): { dueDate: string; undated: boolean } {
  if (raw === null) return { dueDate: "", undated: true };
  if (typeof raw !== "string") {
    throw new Error("截止日期无效，请使用 YYYY-MM-DD、today 或 undated");
  }
  const trimmed = raw.trim();
  const lower = trimmed.toLowerCase();
  if (lower === "today") return { dueDate: today, undated: false };
  if (lower === "undated") return { dueDate: "", undated: true };
  if (isValidIsoDate(trimmed)) return { dueDate: trimmed, undated: false };
  throw new Error("截止日期无效，请使用 YYYY-MM-DD、today 或 undated");
}

function parsePriorityInput(raw: unknown): string {
  if (typeof raw !== "string" || !VALID_PRIORITIES.has(raw.trim())) {
    throw new Error("优先级无效");
  }
  return raw.trim();
}

function parseStatusInput(raw: unknown): TodoStatus {
  const normalized = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  if (!VALID_TODO_STATUSES.has(normalized as TodoStatus)) {
    throw new Error("状态无效，可选：todo、running、review、done");
  }
  return normalized as TodoStatus;
}

function formatWriteSummary(verb: string, item: TodoItem, ownerName: string, overdue: boolean): string {
  const lines = [
    `${verb}：${item.title}`,
    `ID：${item.id}  版本：v${item.version}`,
    `状态：${STATUS_LABEL[item.status]}（${item.status}）  优先级：${item.priority}`,
    `日期：${item.date ? `${item.date}${overdue ? "（已逾期）" : ""}` : "无日期"}  负责人：${ownerName}（${item.owner}）`,
  ];
  return clipText(lines.join("\n"), ITEM_TEXT_MAX);
}

function compareTodos(a: EnrichedTodo, b: EnrichedTodo): number {
  const aDone = a.item.status === "done";
  const bDone = b.item.status === "done";
  if (aDone !== bDone) return aDone ? 1 : -1;
  if (aDone && bDone) return b.item.updatedAt - a.item.updatedAt || b.item.createdAt - a.item.createdAt;

  if (a.overdue !== b.overdue) return a.overdue ? -1 : 1;
  const aDate = a.item.date || "9999-99-99";
  const bDate = b.item.date || "9999-99-99";
  if (aDate !== bDate) return aDate.localeCompare(bDate);

  const aPrio = PRIORITY_RANK[a.item.priority] ?? 9;
  const bPrio = PRIORITY_RANK[b.item.priority] ?? 9;
  if (aPrio !== bPrio) return aPrio - bPrio;

  const aStatus = STATUS_RANK[a.item.status] ?? 9;
  const bStatus = STATUS_RANK[b.item.status] ?? 9;
  if (aStatus !== bStatus) return aStatus - bStatus;

  return b.item.updatedAt - a.item.updatedAt || b.item.createdAt - a.item.createdAt;
}

export class CliTodoService {
  private readonly confirmWaiters = new Map<string, ConfirmWaiter>();
  private readonly unsubCall: () => void;
  private readonly unsubAnswer: () => void;
  private readonly unsubDeviceOffline: () => void;
  private readonly unsubRequestClosed: () => void;
  private readonly today: () => string;
  private readonly linuxCommand?: () => { command: string; expiresAt: number };

  constructor(
    private readonly hub: CliAgentHub,
    private readonly store: CoreStore,
    private readonly todos: TodoModule,
    options: { today?: () => string; linuxCommand?: () => { command: string; expiresAt: number } } = {},
  ) {
    this.today = options.today ?? todayForTodos;
    this.linuxCommand = options.linuxCommand;
    this.unsubCall = this.hub.onTodoCall((deviceId, ref, command, args) => this.handle(deviceId, ref, command, args));
    this.unsubAnswer = this.hub.onCoreAnswer(async (request, decision) => {
      const waiter = this.confirmWaiters.get(request.id);
      if (waiter) {
        this.confirmWaiters.delete(request.id);
        clearTimeout(waiter.timer);
        waiter.resolve(decision === "allow");
      }
      return { outcome: "ok" as const };
    }, TODO_CONFIRM_PREFIX);
    this.unsubDeviceOffline = this.hub.onDeviceOffline((deviceId) => {
      for (const [requestId, waiter] of this.confirmWaiters) {
        if (waiter.deviceId !== deviceId) continue;
        this.confirmWaiters.delete(requestId);
        clearTimeout(waiter.timer);
        waiter.resolve(false);
      }
    });
    this.unsubRequestClosed = this.hub.onRequestClosed((requestId) => {
      const waiter = this.confirmWaiters.get(requestId);
      if (!waiter) return;
      this.confirmWaiters.delete(requestId);
      clearTimeout(waiter.timer);
      waiter.resolve(false);
    });
  }

  close(): void {
    this.unsubCall();
    this.unsubAnswer();
    this.unsubDeviceOffline();
    this.unsubRequestClosed();
    for (const [requestId, waiter] of this.confirmWaiters) {
      clearTimeout(waiter.timer);
      this.hub.closeCoreRequest(requestId, "gone");
      waiter.resolve(false);
    }
    this.confirmWaiters.clear();
  }

  private botNameMap(): Map<string, string> {
    const map = new Map<string, string>();
    for (const row of this.store.all("SELECT id, name FROM bots WHERE workspace_id=?", this.store.workspace)) {
      const botId = String(row.id);
      const name = typeof row.name === "string" && row.name.trim() ? row.name.trim() : botId;
      map.set(botId, name);
    }
    return map;
  }

  private resolveOwnerInput(raw: unknown): string {
    if (typeof raw !== "string" || !raw.trim()) {
      throw new Error("请选择可用的助手");
    }
    const trimmed = raw.trim();
    if (trimmed.toLowerCase() === "me" || trimmed === "我") return "me";
    const byId = this.store.get(
      "SELECT id FROM bots WHERE id=? AND workspace_id=? AND status='active'",
      trimmed,
      this.store.workspace,
    );
    if (byId) return String(byId.id);
    const lower = trimmed.toLowerCase();
    const matches = this.store
      .all("SELECT id, name FROM bots WHERE workspace_id=? AND status='active'", this.store.workspace)
      .filter((row) => typeof row.name === "string" && row.name.trim().toLowerCase() === lower);
    if (matches.length === 1) return String(matches[0]!.id);
    if (matches.length > 1) throw new Error("找到多个同名助手，请改用助手 ID 指定 --owner");
    throw new Error("请选择可用的助手");
  }

  private enrich(item: TodoItem, botNames: Map<string, string>, today: string): EnrichedTodo {
    const ownerName = item.owner === "me" ? "我" : (botNames.get(item.owner) ?? item.owner);
    const overdue = item.status !== "done" && Boolean(item.date) && item.date < today;
    return { item, ownerName, overdue };
  }

  private async requestDeleteConfirmation(
    deviceId: string,
    sessionKey: CliSessionKey,
    summary: string,
    detail: string,
  ): Promise<boolean> {
    const requestId = this.hub.addCoreRequest(sessionKey, {
      kind: "permission",
      tool: TODO_CONFIRM_TOOL,
      summary,
      detail,
      expiresAt: now() + CONFIRM_TTL_MS,
    });
    if (!requestId) throw new Error("无法发起删除确认卡片，请确认当前会话在线");
    return await new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => {
        if (!this.confirmWaiters.delete(requestId)) return;
        this.hub.closeCoreRequest(requestId, "timeout");
        resolve(false);
      }, DEFAULT_WAIT_MS);
      timer.unref?.();
      this.confirmWaiters.set(requestId, { deviceId, sessionKey, resolve, timer });
    });
  }

  private handle: TodoCallHandler = async (deviceId, ref, command, args) => {
    const sessionKey = cliKey(deviceId, ref);
    const actor = `cli-session:${sessionKey}`;
    try {
      switch (command) {
        case "list":
          return this.handleList(args);
        case "show":
        case "get":
          return this.handleShow(args);
        case "create":
          return this.handleCreate(args, actor);
        case "update":
          return this.handleUpdate(args, actor);
        case "done":
          return this.handleDone(args, actor);
        case "delete":
          return await this.handleDelete(deviceId, ref, sessionKey, args, actor);
        case "linux.command": {
          if (!this.linuxCommand) return { ok: false, error: "Core 暂不支持接入 Linux 机器" };
          const pairing = this.linuxCommand();
          return { ok: true, text: pairing.command, data: { command: pairing.command, expiresAt: pairing.expiresAt } };
        }
        default:
          return { ok: false, error: `未知待办子命令: ${command}` };
      }
    } catch (error) {
      return {
        ok: false,
        error: error instanceof Error ? error.message : "待办命令执行失败",
      };
    }
  };

  private handleList(args: Record<string, unknown>) {
    const rawStatus = typeof args.status === "string" && args.status.trim() ? args.status.trim().toLowerCase() : "open";
    if (!VALID_STATUS_FILTERS.has(rawStatus)) {
      return { ok: false, error: "状态无效，可选：open、all、todo、running、review、done" };
    }

    const rawDate = typeof args.date === "string" ? args.date.trim() : "";
    const dateFilter = rawDate.toLowerCase();
    if (
      dateFilter &&
      dateFilter !== "today" &&
      dateFilter !== "overdue" &&
      dateFilter !== "undated" &&
      !isValidIsoDate(rawDate)
    ) {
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
        if (entry.overdue) counts.overdue += 1;
        else if (entry.item.date === today) counts.dueToday += 1;
        else if (!entry.item.date) counts.undated += 1;
      }
    }

    const ownerLower = ownerFilter.toLowerCase();
    const queryLower = queryFilter.toLowerCase();

    const matched = all.filter((entry) => {
      const { item, ownerName, overdue } = entry;
      if (rawStatus === "open") {
        if (item.status === "done") return false;
      } else if (rawStatus !== "all") {
        if (item.status !== rawStatus) return false;
      }

      if (ownerFilter) {
        if (ownerLower === "me" || ownerFilter === "我") {
          if (item.owner !== "me") return false;
        } else if (item.owner !== ownerFilter && ownerName.toLowerCase() !== ownerLower) {
          return false;
        }
      }

      if (dateFilter === "today") {
        if (item.date !== today) return false;
      } else if (dateFilter === "overdue") {
        if (!overdue) return false;
      } else if (dateFilter === "undated") {
        if (item.date !== "") return false;
      } else if (rawDate) {
        if (item.date !== rawDate) return false;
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
        if (!haystack.includes(queryLower)) return false;
      }

      return true;
    });

    matched.sort(compareTodos);
    const shown = matched.slice(0, limit);
    const truncated = matched.length > shown.length;

    const summaryParts: string[] = [];
    if (counts.todo) summaryParts.push(`待处理 ${counts.todo}`);
    if (counts.running) summaryParts.push(`执行中 ${counts.running}`);
    if (counts.review) summaryParts.push(`待确认 ${counts.review}`);
    if (counts.done) summaryParts.push(`已完成 ${counts.done}`);
    if (counts.overdue) summaryParts.push(`逾期 ${counts.overdue}`);

    let text: string;
    if (all.length === 0) {
      text = "暂无待办。";
    } else if (shown.length === 0) {
      if (rawStatus === "open" && !ownerFilter && !dateFilter && !queryFilter && counts.done > 0) {
        text = `暂无未完成待办（另有 ${counts.done} 条已完成，可用 nex todo list --status all 查看）。`;
      } else {
        text = `没有符合条件的待办（当前共 ${all.length} 条，未完成 ${counts.open} 条）。`;
      }
    } else {
      const header = `待办（未完成 ${counts.open} / 共 ${all.length}，今日 ${today}${summaryParts.length ? `；${summaryParts.join("、")}` : ""}）`;
      const lines: string[] = [header];
      for (const { item, ownerName, overdue } of shown) {
        const stepTotal = item.steps.length;
        const stepDone = item.steps.filter((s) => s.done).length;
        const stepSuffix = stepTotal > 0 ? `  (步骤 ${stepDone}/${stepTotal})` : "";
        const attachCount = item.attachments?.length ?? 0;
        const attachSuffix = attachCount > 0 ? `  (附件 ${attachCount})` : "";
        lines.push(
          `- [${STATUS_LABEL[item.status]}][${item.priority}][${formatDateTag(item, overdue)}][${ownerName}] ${item.id}  ${item.title}${stepSuffix}${attachSuffix}`,
        );
        const preview = singleLinePreview(item.description, LIST_DESC_PREVIEW_MAX);
        if (preview) lines.push(`  备注：${preview}`);
      }
      if (truncated) {
        lines.push(`（仅显示前 ${shown.length} 条，共匹配 ${matched.length} 条，可加 --limit 或筛选条件）`);
      }
      if (rawStatus === "open" && counts.done > 0) {
        lines.push(`（另有 ${counts.done} 条已完成待办，可用 --status all 查看；查看单条详情请用 nex todo show <id>）`);
      } else {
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

  private handleShow(args: Record<string, unknown>) {
    const todoId = extractTodoId(args, "缺少待办 ID，用法: nex todo show <id>");
    const item = this.todos.get(todoId);
    const today = this.today();
    const botNames = this.botNameMap();
    const { ownerName, overdue } = this.enrich(item, botNames, today);
    const sourceChannel = resolveNativeChannelContext(this.store, { todoId: item.id });

    const lines: string[] = [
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

  private handleCreate(args: Record<string, unknown>, actor: string) {
    if (typeof args.title !== "string" || !args.title.trim()) {
      return {
        ok: false,
        error: "缺少待办标题，用法: nex todo create --title <标题> [--description <描述>|--file <正文文件>] [--priority 高|普通|低] [--date <YYYY-MM-DD>|today|undated] [--owner me|<助手名或ID>] [--status todo|running|review|done]",
      };
    }
    const today = this.today();
    const description =
      args.description === undefined || args.description === null
        ? ""
        : typeof args.description === "string"
          ? args.description
          : (() => {
              throw new Error("请输入有效内容（长度超出限制或类型不正确）");
            })();
    const priority = args.priority === undefined ? "普通" : parsePriorityInput(args.priority);
    const status = args.status === undefined ? "todo" : parseStatusInput(args.status);
    const owner = args.owner === undefined ? "me" : this.resolveOwnerInput(args.owner);
    const date = args.date === undefined ? { dueDate: today, undated: false } : parseDateInput(args.date, today);

    const item = this.todos.createCli({
      title: args.title,
      description,
      owner,
      dueDate: date.dueDate,
      undated: date.undated,
      priority,
      status,
      actor,
    });
    const { ownerName, overdue } = this.enrich(item, this.botNameMap(), today);
    return {
      ok: true,
      text: formatWriteSummary("已创建待办", item, ownerName, overdue),
      data: {
        today,
        item: {
          ...item,
          ownerName,
          overdue,
        },
      },
    };
  }

  private handleUpdate(args: Record<string, unknown>, actor: string) {
    const todoId = extractTodoId(
      args,
      "缺少待办 ID，用法: nex todo update <id> [--title <标题>] [--description <描述>|--file <正文文件>] [--priority 高|普通|低] [--date <YYYY-MM-DD>|today|undated] [--owner me|<助手名或ID>] [--status todo|running|review|done] [--version <v>]",
    );
    const hasChanges = ["title", "description", "priority", "date", "owner", "status"].some(
      (key) => args[key] !== undefined,
    );
    if (!hasChanges) {
      return {
        ok: false,
        error: "请至少指定一个要修改的字段（--title / --description / --file / --priority / --date / --owner / --status）",
      };
    }
    const today = this.today();
    const title =
      args.title === undefined
        ? undefined
        : typeof args.title === "string"
          ? args.title
          : (() => {
              throw new Error("请输入有效内容（长度超出限制或为空）");
            })();
    const description =
      args.description === undefined
        ? undefined
        : args.description === null
          ? ""
          : typeof args.description === "string"
            ? args.description
            : (() => {
                throw new Error("请输入有效内容（长度超出限制或类型不正确）");
              })();
    const priority = args.priority === undefined ? undefined : parsePriorityInput(args.priority);
    const status = args.status === undefined ? undefined : parseStatusInput(args.status);
    const owner = args.owner === undefined ? undefined : this.resolveOwnerInput(args.owner);
    const date = args.date === undefined ? undefined : parseDateInput(args.date, today);
    const expectedVersion = asStrictInt(args.expectedVersion ?? args.version, "version");

    const item = this.todos.updateCli({
      id: todoId,
      title,
      description,
      owner,
      date,
      priority,
      status,
      expectedVersion,
      actor,
    });
    const { ownerName, overdue } = this.enrich(item, this.botNameMap(), today);
    return {
      ok: true,
      text: formatWriteSummary("已更新待办", item, ownerName, overdue),
      data: {
        today,
        item: {
          ...item,
          ownerName,
          overdue,
        },
      },
    };
  }

  private handleDone(args: Record<string, unknown>, actor: string) {
    const todoId = extractTodoId(args, "缺少待办 ID，用法: nex todo done <id> [--version <v>]");
    const expectedVersion = asStrictInt(args.expectedVersion ?? args.version, "version");
    const today = this.today();
    const { item, alreadyDone } = this.todos.completeCli(todoId, expectedVersion, actor);
    const { ownerName, overdue } = this.enrich(item, this.botNameMap(), today);
    const text = alreadyDone
      ? `待办已是已完成状态：${item.title}（${item.id}，v${item.version}）`
      : `已完成待办：${item.title}（${item.id}，v${item.version}）`;
    return {
      ok: true,
      text: clipText(text, ITEM_TEXT_MAX),
      data: {
        today,
        alreadyDone,
        item: {
          ...item,
          ownerName,
          overdue,
        },
      },
    };
  }

  private async handleDelete(
    deviceId: string,
    ref: CliSessionRef,
    sessionKey: CliSessionKey,
    args: Record<string, unknown>,
    actor: string,
  ) {
    const todoId = extractTodoId(args, "缺少待办 ID，用法: nex todo delete <id> [--version <v>]");
    const expectedVersion = asStrictInt(args.expectedVersion ?? args.version, "version");
    const preview = this.todos.get(todoId);
    if (expectedVersion !== undefined && expectedVersion !== preview.version) {
      return { ok: false, error: "待办已在其他设备更新，请刷新后重试" };
    }
    if (preview.status === "running" && preview.taskId) {
      return { ok: false, error: "请先停止执行" };
    }
    const today = this.today();
    const { ownerName } = this.enrich(preview, this.botNameMap(), today);
    const connGen = this.hub.linkGen(deviceId);
    const sessionGen = this.hub.sessionLiveGen(deviceId, ref);
    const approved = await this.requestDeleteConfirmation(
      deviceId,
      sessionKey,
      `删除待办「${preview.title}」`,
      `将删除待办 ${preview.id}（v${preview.version}，状态 ${STATUS_LABEL[preview.status]}，优先级 ${preview.priority}，日期 ${preview.date || "无日期"}，负责人 ${ownerName}）`,
    );
    if (!approved) {
      return { ok: false, error: "用户拒绝或删除审批超时，未执行删除" };
    }
    if (!this.hub.isCallContextLive(deviceId, ref, connGen, sessionGen)) {
      return { ok: false, error: "会话或设备连接已中断，已取消删除" };
    }
    const deleted = this.todos.deleteCli(todoId, expectedVersion ?? preview.version, actor);
    return {
      ok: true,
      text: clipText(`已删除待办：${deleted.title}（${deleted.id}）`, ITEM_TEXT_MAX),
      data: deleted,
    };
  }
}
