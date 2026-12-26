import { decisionColumns } from "./dispatch-decision.ts";
import { publicModelFailure } from "../model-errors.ts";
// Read-only task overview ("任务总览") for the Agent area: aggregates waiting-on-user items
// (pending requests, dispatch decisions, unseen errors), Bot dispatches (`bot_cli_dispatches`)
// and multi-agent collaboration runs (`cli_team_*`) into one snapshot.
import {
  CLI_ERROR_TEXT,
  isCliErrorCode,
  summarizeUserMessage,
  type CliDispatchLink,
  type CliEngine,
  type CliRequestView,
  type CliSessionKey,
  type CliSessionView,
} from "../../../shared/cli-agents.ts";
import {
  BOARD_MAX_DISPATCHES,
  BOARD_MAX_RUNS,
  BOARD_MAX_WAITING,
  BOARD_NOTE_MAX,
  BOARD_RECENT_MS,
  BOARD_WAITING_TEXT_MAX,
  type CliBoard,
  type CliBoardDispatch,
  type CliBoardDispatchStatus,
  type CliBoardRun,
  type CliBoardTask,
  type CliBoardTaskStatus,
  type CliBoardWaitingItem,
} from "../../../shared/cli-board.ts";
import { parseDispatchChecks } from "../../../shared/cli-dispatch.ts";
import type { CliTeamRunStatus } from "../../../shared/cli-team.ts";
import type { CoreStore, Row } from "../store.ts";
import { teamDispatchLink, UNCLAIMED_TEAM_RUN } from "./team-links.ts";
import { displayTeamRunTitle } from "./team-title.ts";
import type { CliAttention } from "./attention.ts";
import { CORE_REQUEST_PREFIX, type CliAgentHub } from "./hub.ts";

export interface BoardWaitingSources {
  hub?: Pick<CliAgentHub, "visibleSessions" | "requests">;
  attention?: Pick<CliAttention, "snapshot">;
}

const ENGINE_LABEL: Record<CliEngine, string> = {
  claude: "Claude",
  codex: "Codex",
  zcode: "ZCode",
  pi: "Pi",
  agy: "Antigravity",
};

interface WorkerInfo {
  id: string;
  name: string;
  sessionKey: CliSessionKey | null;
  role?: string;
}

interface TaskMeta {
  id: string;
  row: Row;
  title: string;
  status: CliBoardTaskStatus;
  worker?: WorkerInfo;
  rawAfter: string[];
}

function clipNote(value: string | undefined, max = BOARD_NOTE_MAX): string | undefined {
  if (!value) return undefined;
  const clean = value.trim();
  if (!clean) return undefined;
  if (clean.length <= max) return clean;
  let end = max - 1;
  const code = clean.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  return `${clean.slice(0, end).trimEnd()}…`;
}

function parseStringArray(raw: unknown): string[] {
  if (typeof raw !== "string") return [];
  try {
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === "string") : [];
  } catch {
    return [];
  }
}

export function decryptBoardText(store: CoreStore, raw: unknown): string | undefined {
  if (typeof raw !== "string" || !raw) return undefined;
  try {
    const text = store.decrypt(raw).trim();
    return text || undefined;
  } catch {
    return undefined;
  }
}

/** Extracts the concise summary from `cli_team_tasks.result` (encrypted JSON `StoredTaskResult`, or encrypted plain text). */
export function extractResultSummary(store: CoreStore, raw: unknown): string | undefined {
  const plain = decryptBoardText(store, raw);
  if (!plain) return undefined;
  try {
    const parsed: unknown = JSON.parse(plain);
    if (typeof parsed === "string") return parsed.trim() || undefined;
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const rec = parsed as Record<string, unknown>;
      for (const field of ["brief", "summary", "body"] as const) {
        const value = rec[field];
        if (typeof value === "string" && value.trim()) return value.trim();
      }
      return undefined;
    }
    return undefined;
  } catch {
    return plain;
  }
}

function formatTitles(titles: readonly string[]): string {
  return titles.map((title) => `「${title}」`).join("、");
}

function failedTaskNote(
  store: CoreStore,
  taskId: string,
  resultRaw: unknown,
  sessionKey: CliSessionKey | null,
): string | undefined {
  const reported = extractResultSummary(store, resultRaw);
  if (reported) return clipNote(publicModelFailure(reported));

  const dispatch = store.get(
    `SELECT d.status, d.failures, o.error_code
     FROM cli_team_dispatches d
     LEFT JOIN cli_agent_ops o ON o.id = d.start_op_id
     WHERE d.task_id=?
     ORDER BY d.created_at DESC, d.rowid DESC
     LIMIT 1`,
    taskId,
  );
  if (!dispatch) return undefined;

  const failures = Number(dispatch.failures ?? 0);
  const status = String(dispatch.status);
  const errorCode = typeof dispatch.error_code === "string" ? dispatch.error_code.trim() : "";
  if (errorCode) {
    const detail = isCliErrorCode(errorCode) ? CLI_ERROR_TEXT[errorCode] : publicModelFailure(errorCode);
    return clipNote(failures > 1 ? `启动失败（${detail}，失败 ${failures} 次）` : `启动失败（${detail}）`);
  }
  if (failures > 0) {
    return clipNote(failures > 1 ? `启动失败（失败 ${failures} 次）` : "启动失败");
  }
  if (status === "failed") {
    return clipNote(sessionKey ? "会话意外停止" : "启动失败");
  }
  if (status === "unknown") return "启动结果未知";
  if (status === "stopped") return "工人已停止";
  return undefined;
}

function blockedTaskNote(
  meta: TaskMeta,
  resolveDep: (dep: string) => TaskMeta | undefined,
): string | undefined {
  const direct: TaskMeta[] = [];
  const seenDirect = new Set<string>();
  for (const dep of meta.rawAfter) {
    const upstream = resolveDep(dep);
    if (upstream && !seenDirect.has(upstream.id)) {
      seenDirect.add(upstream.id);
      direct.push(upstream);
    }
  }

  const directFailed = direct.filter((item) => item.status === "failed");
  if (directFailed.length) {
    return clipNote(`前置任务${formatTitles(directFailed.map((item) => item.title))}失败`);
  }
  const directCancelled = direct.filter((item) => item.status === "cancelled");
  if (directCancelled.length) {
    return clipNote(`前置任务${formatTitles(directCancelled.map((item) => item.title))}已取消`);
  }
  const directBlocked = direct.filter((item) => item.status === "blocked");
  if (directBlocked.length) {
    // Walk transitive blocked dependencies to surface the root failed/cancelled predecessor.
    const visited = new Set<string>([meta.id]);
    const queue = [...directBlocked];
    const rootFailed: TaskMeta[] = [];
    const rootCancelled: TaskMeta[] = [];
    const seenRoot = new Set<string>();
    while (queue.length > 0) {
      const current = queue.shift()!;
      if (visited.has(current.id)) continue;
      visited.add(current.id);
      for (const dep of current.rawAfter) {
        const upstream = resolveDep(dep);
        if (!upstream || visited.has(upstream.id)) continue;
        if (upstream.status === "failed") {
          if (!seenRoot.has(upstream.id)) {
            seenRoot.add(upstream.id);
            rootFailed.push(upstream);
          }
        } else if (upstream.status === "cancelled") {
          if (!seenRoot.has(upstream.id)) {
            seenRoot.add(upstream.id);
            rootCancelled.push(upstream);
          }
        } else if (upstream.status === "blocked") {
          queue.push(upstream);
        }
      }
    }
    if (rootFailed.length) {
      return clipNote(`前置任务${formatTitles(rootFailed.map((item) => item.title))}失败`);
    }
    if (rootCancelled.length) {
      return clipNote(`前置任务${formatTitles(rootCancelled.map((item) => item.title))}已取消`);
    }
    return clipNote(`前置任务${formatTitles(directBlocked.map((item) => item.title))}已阻塞`);
  }
  if (meta.rawAfter.length) {
    return clipNote(`前置任务${formatTitles(meta.rawAfter)}未完成`);
  }
  return "前置任务未完成";
}

/** The collaboration list uses the same dispatch fields without the board's legacy time-overlap fallback. */
export function dispatchOverview(row: Row) {
  const status = row.answer_pending ? "running" : row.status as CliBoardDispatchStatus;
  return {
    id: String(row.id), botId: String(row.bot_id), sessionKey: String(row.session_key) as CliSessionKey,
    title: String(row.title), status, reworkCount: Number(row.rework_count ?? 0),
    ...(status === "needs_user" && typeof row.question === "string" && row.question.trim() ? { question: row.question } : {}),
    createdAt: Number(row.created_at), updatedAt: Number(row.updated_at),
  };
}

function readDispatches(store: CoreStore, cutoff: number): CliBoardDispatch[] {
  const rows = store.all(
    `SELECT d.id, d.bot_id, b.name AS bot_name, d.session_key, d.title, d.done_when_json, d.checks_json,
            d.status, d.rework_count, d.question, ${decisionColumns}, d.created_at, d.updated_at,
            (SELECT json_group_array(json_extract(value, '$.id')) FROM json_each(d.team_runs_json)) AS team_ids,
            CASE WHEN d.team_runs_json IS NULL THEN (SELECT r.id FROM cli_team_runs r
             WHERE r.lead_key = d.session_key
               AND ${UNCLAIMED_TEAM_RUN}
               AND (r.status IN ('active','paused') OR COALESCE(r.finished_at, r.updated_at) >= d.created_at)
               AND (d.status IN ('running','reviewing','needs_user') OR r.created_at <= d.updated_at)
             ORDER BY r.created_at DESC, r.rowid DESC
             LIMIT 1) END AS legacy_run_id
     FROM bot_cli_dispatches d
     JOIN bots b ON b.id = d.bot_id
     WHERE b.workspace_id = ? AND b.owner_user_id = ?
       AND (d.status IN ('running','reviewing','needs_user')
            OR (d.status IN ('accepted','cancelled') AND d.updated_at >= ?))
     ORDER BY CASE d.status
                WHEN 'needs_user' THEN 0
                WHEN 'reviewing' THEN 1
                WHEN 'running' THEN 2
                ELSE 3
              END ASC,
              d.updated_at DESC,
              d.created_at DESC,
              d.rowid DESC
     LIMIT ?`,
    store.workspace,
    store.owner,
    cutoff,
    BOARD_MAX_DISPATCHES,
  );

  return rows.map((row) => {
    const teamRunIds = parseStringArray(row.team_ids);
    const teamRunId = teamRunIds.at(-1) ?? (typeof row.legacy_run_id === "string" ? row.legacy_run_id : undefined);
    return {
      ...dispatchOverview(row),
      botName: String(row.bot_name),
      doneWhen: parseStringArray(row.done_when_json),
      checks: parseDispatchChecks(JSON.parse(String(row.checks_json))),
      ...(teamRunIds.length ? { teamRunIds } : {}),
      ...(teamRunId !== undefined ? { teamRunId } : {}),
    };
  });
}

function readRunTasks(store: CoreStore, runId: string, link: CliDispatchLink): CliBoardTask[] {
  const workerRows = store.all(
    "SELECT id, name, session_key, role FROM cli_team_workers WHERE run_id=? ORDER BY created_at ASC, rowid ASC",
    runId,
  );
  const workerById = new Map<string, WorkerInfo>();
  for (const row of workerRows) {
    const workerId = String(row.id);
    const role = typeof row.role === "string" && row.role.trim() ? row.role.trim() : undefined;
    workerById.set(workerId, {
      id: workerId,
      name: String(row.name),
      sessionKey: typeof row.session_key === "string" && row.session_key ? row.session_key as CliSessionKey : null,
      ...(role ? { role } : {}),
    });
  }

  const taskRows = store.all(
    `SELECT id, worker_id, role, title, after_json, status, rounds, result, created_at, updated_at
     FROM cli_team_tasks
     WHERE run_id=?
     ORDER BY created_at ASC, rowid ASC`,
    runId,
  );

  const metas: TaskMeta[] = [];
  const taskById = new Map<string, TaskMeta>();
  // `team.ts` writes worker names into `after_json`; map worker names to their latest task in the run.
  const taskByWorkerName = new Map<string, TaskMeta>();
  for (const row of taskRows) {
    const taskId = String(row.id);
    const worker = typeof row.worker_id === "string" ? workerById.get(row.worker_id) : undefined;
    const rawAfter = parseStringArray(row.after_json).map((item) => item.trim()).filter(Boolean);
    const meta: TaskMeta = {
      id: taskId,
      row,
      title: String(row.title),
      status: String(row.status) as CliBoardTaskStatus,
      ...(worker ? { worker } : {}),
      rawAfter,
    };
    metas.push(meta);
    taskById.set(taskId, meta);
    if (worker) taskByWorkerName.set(worker.name, meta);
  }

  const resolveDep = (dep: string): TaskMeta | undefined => taskById.get(dep) ?? taskByWorkerName.get(dep);

  return metas.map((meta) => {
    const { row, worker, status } = meta;
    const role = typeof row.role === "string" && row.role.trim()
      ? row.role.trim()
      : worker?.role;
    const sessionKey = worker?.sessionKey ?? null;

    const after: string[] = [];
    const seenAfter = new Set<string>();
    for (const dep of meta.rawAfter) {
      const resolved = resolveDep(dep)?.id ?? dep;
      if (seenAfter.has(resolved)) continue;
      seenAfter.add(resolved);
      after.push(resolved);
    }

    let note: string | undefined;
    if (status === "succeeded") {
      note = clipNote(extractResultSummary(store, row.result));
    } else if (status === "failed") {
      note = failedTaskNote(store, meta.id, row.result, sessionKey);
    } else if (status === "blocked") {
      note = blockedTaskNote(meta, resolveDep);
    }

    return {
      id: meta.id,
      runId,
      ...link,
      title: meta.title,
      ...(role ? { role } : {}),
      status,
      ...(worker ? { workerName: worker.name } : {}),
      sessionKey,
      after,
      ...(note ? { note } : {}),
      rounds: Number(row.rounds ?? 0),
      updatedAt: Number(row.updated_at),
    };
  });
}

function readRuns(store: CoreStore, cutoff: number): CliBoardRun[] {
  const rows = store.all(
    `SELECT r.id, r.lead_key, r.title, r.status, r.summary, r.created_at, r.updated_at, r.finished_at,
            (SELECT COUNT(*) FROM cli_team_mail m WHERE m.run_id = r.id AND m.status = 'held') AS held_count
     FROM cli_team_runs r
     WHERE r.status IN ('active','paused')
        OR (r.status IN ('finished','cancelled') AND COALESCE(r.finished_at, r.updated_at) >= ?)
     ORDER BY CASE WHEN r.status IN ('active','paused') THEN 0 ELSE 1 END ASC,
              r.updated_at DESC,
              r.created_at DESC,
              r.rowid DESC
     LIMIT ?`,
    cutoff,
    BOARD_MAX_RUNS,
  );

  return rows.map((row) => {
    const runId = String(row.id);
    const link = teamDispatchLink(store, runId);
    const heldCount = Number(row.held_count ?? 0);
    const summary = decryptBoardText(store, row.summary);
    const tasks = readRunTasks(store, runId, link);
    return {
      id: runId,
      ...link,
      leadKey: String(row.lead_key) as CliSessionKey,
      title: displayTeamRunTitle(row.title, tasks),
      status: String(row.status) as CliTeamRunStatus,
      ...(summary ? { summary } : {}),
      ...(heldCount > 0 ? { heldCount } : {}),
      tasks,
      createdAt: Number(row.created_at),
      updatedAt: Number(row.updated_at),
      ...(row.finished_at !== null && row.finished_at !== undefined ? { finishedAt: Number(row.finished_at) } : {}),
    };
  });
}

function waitingItemFromRequest(req: CliRequestView, sessionTitle: string): CliBoardWaitingItem {
  const tool = req.tool.trim();
  if (req.kind === "question") {
    const questions = req.questions ?? [];
    const first = questions[0];
    const rawQuestion = first?.question ?? "";
    const options = first?.options?.map((option) => option.label).filter((label) => label.length > 0) ?? [];
    const singleChoice = questions.length === 1 && first !== undefined && first.multiSelect !== true && options.length > 0;
    return {
      id: `request:${req.id}`,
      sessionKey: req.key,
      sessionTitle,
      kind: "request",
      text: clipNote(rawQuestion || req.summary, BOARD_WAITING_TEXT_MAX) ?? "等待你的回复",
      since: req.createdAt,
      requestId: req.id,
      requestKind: req.kind,
      ...(tool ? { tool } : {}),
      ...(rawQuestion ? { question: rawQuestion } : {}),
      ...(options.length > 0 ? { options } : {}),
      ...(singleChoice ? { singleChoice: true } : {}),
    };
  }
  if (req.kind === "permission") {
    const summary = req.summary.trim();
    const rawText = tool && !tool.startsWith(CORE_REQUEST_PREFIX)
      ? (summary ? `${tool}：${summary}` : tool)
      : (summary || tool || "等待审批");
    return {
      id: `request:${req.id}`,
      sessionKey: req.key,
      sessionTitle,
      kind: "request",
      text: clipNote(rawText, BOARD_WAITING_TEXT_MAX) ?? "等待审批",
      since: req.createdAt,
      requestId: req.id,
      requestKind: req.kind,
      ...(tool ? { tool } : {}),
    };
  }
  const fallback = req.kind === "secret-reveal" ? "密钥查看请求" : "密钥填写请求";
  return {
    id: `request:${req.id}`,
    sessionKey: req.key,
    sessionTitle,
    kind: "request",
    text: clipNote(req.summary, BOARD_WAITING_TEXT_MAX) ?? fallback,
    since: req.createdAt,
    requestId: req.id,
    requestKind: req.kind,
    ...(tool ? { tool } : {}),
  };
}

/** Snapshot requests once. A session waiting only for a hidden approval needs no user decision. */
export function boardUserActions(store: CoreStore, hub: Pick<CliAgentHub, "requests">, sessions: CliSessionView[], at: number) {
  const activeWorkbench = new Map<string, { title: string; archived: boolean }>();
  const deletedWorkbench = new Set<string>();
  for (const row of store.all(
    `SELECT session_key, title, archived, deleted_at FROM cli_agent_workbench
     WHERE session_key IN (SELECT value FROM json_each(?)) ORDER BY updated_at DESC, rowid DESC`,
    JSON.stringify(sessions.map(session => session.key)),
  )) {
    const key = String(row.session_key);
    if (row.deleted_at !== null && row.deleted_at !== undefined) {
      deletedWorkbench.add(key);
      continue;
    }
    if (!activeWorkbench.has(key)) {
      activeWorkbench.set(key, {
        title: typeof row.title === "string" ? row.title : "",
        archived: Number(row.archived ?? 0) === 1,
      });
    }
  }

  const eligible = new Map<CliSessionKey, { session: CliSessionView; title: string }>();
  for (const session of sessions) {
    if (!session.online || session.hidden || session.archived) continue;
    const wb = activeWorkbench.get(session.key);
    if (wb?.archived) continue;
    if (!wb && deletedWorkbench.has(session.key)) continue;
    const wbTitle = wb?.title ? summarizeUserMessage(wb.title).trim() : "";
    eligible.set(session.key, { session, title: wbTitle });
  }
  const requests = eligible.size ? hub.requests().filter(req =>
    eligible.has(req.key) && (!Number.isFinite(req.expiresAt) || req.expiresAt > at)) : [];
  const allPending = new Set(eligible.size ? hub.requests(undefined, { includeHidden: true }).map(req => req.key) : []);
  const waitingWithoutCard = (session: CliSessionView) => session.state === "waiting" && !allPending.has(session.key);
  return { eligible, requests, waitingWithoutCard };
}

function readWaiting(store: CoreStore, at: number, sources: BoardWaitingSources): CliBoardWaitingItem[] {
  if (typeof sources.hub?.visibleSessions !== "function" || typeof sources.hub?.requests !== "function") {
    return [];
  }

  const workerTitles = new Map<string, string>();
  for (const row of store.all(
    "SELECT session_key, title FROM cli_team_workers WHERE session_key IS NOT NULL ORDER BY created_at DESC, rowid DESC",
  )) {
    const key = String(row.session_key);
    const title = typeof row.title === "string" ? row.title.trim() : "";
    if (title && !workerTitles.has(key)) workerTitles.set(key, title);
  }

  const { eligible, requests, waitingWithoutCard } = boardUserActions(store, sources.hub, sources.hub.visibleSessions(), at);
  for (const entry of eligible.values()) {
    const { session, title: wbTitle } = entry;
    const workerTitle = workerTitles.get(session.key) ?? "";
    const ownTitle = summarizeUserMessage(session.title).trim();
    entry.title = wbTitle || workerTitle || ownTitle || `${ENGINE_LABEL[session.engine]} 会话`;
  }
  if (!eligible.size) return [];

  const items: CliBoardWaitingItem[] = [];
  for (const req of requests) {
    const entry = eligible.get(req.key);
    if (!entry) continue;
    items.push(waitingItemFromRequest(req, entry.title));
  }

  const attention = sources.attention?.snapshot();
  if (attention) {
    for (const view of attention.sessions) {
      const entry = eligible.get(view.key);
      if (!entry) continue;
      if (view.phase === "needs_you") {
        if (!waitingWithoutCard(entry.session)) continue;
        items.push({
          id: `waiting:${view.key}`,
          sessionKey: view.key,
          sessionTitle: entry.title,
          kind: "request",
          text: clipNote(entry.session.waitingFor, BOARD_WAITING_TEXT_MAX) ?? "等待你的回复",
          since: view.since,
        });
      } else if (view.phase === "decide") {
        const dispatch = view.dispatch;
        if (!dispatch || dispatch.status !== "needs_user") continue;
        items.push({
          id: `decide:${dispatch.id}`,
          sessionKey: view.key,
          sessionTitle: entry.title,
          kind: "decide",
          text: clipNote(dispatch.question, BOARD_WAITING_TEXT_MAX) ?? clipNote(dispatch.title, BOARD_WAITING_TEXT_MAX) ?? "待你决定",
          since: view.since,
          dispatchId: dispatch.id,
          ...(dispatch.questionId && { questionId: dispatch.questionId }),
          ...(dispatch.options && { options: dispatch.options }),
        });
      } else if (view.phase === "error") {
        items.push({
          id: `error:${view.key}`,
          sessionKey: view.key,
          sessionTitle: entry.title,
          kind: "error",
          text: clipNote(view.error && publicModelFailure(view.error), BOARD_WAITING_TEXT_MAX) ?? "上一轮执行出错",
          since: view.since,
        });
      }
    }
  }

  items.sort((a, b) => b.since - a.since || a.id.localeCompare(b.id));
  return items.slice(0, BOARD_MAX_WAITING);
}

/** Reads the Agent-area task overview snapshot without contacting devices. */
export function readBoard(store: CoreStore, at = Date.now(), sources?: BoardWaitingSources): CliBoard {
  const cutoff = at - BOARD_RECENT_MS;
  return {
    dispatches: readDispatches(store, cutoff),
    runs: readRuns(store, cutoff),
    ...(sources !== undefined ? { waiting: readWaiting(store, at, sources) } : {}),
    at,
  };
}
