// Task overview ("任务") strict parser and pure view helpers for `GET /api/cli-agents/board`.
// Pure TypeScript with no React or DOM APIs so view logic stays unit-testable.
import { isCliKey, type CliSessionKey } from "../../../shared/cli-agents";
import {
  BOARD_MAX_DISPATCHES,
  BOARD_MAX_RUNS,
  BOARD_NOTE_MAX,
  type CliBoard,
  type CliBoardDispatch,
  type CliBoardDispatchStatus,
  type CliBoardRun,
  type CliBoardTask,
  type CliBoardTaskStatus,
} from "../../../shared/cli-board";
import { parseDispatchChecks } from "../../../shared/cli-dispatch";
import { CLI_TEAM_RUN_STATUSES, isRunLive, type CliTeamRunStatus } from "../../../shared/cli-team";

export const BOARD_DISPATCH_STATUSES: readonly CliBoardDispatchStatus[] = [
  "running",
  "reviewing",
  "needs_user",
  "accepted",
  "cancelled",
];

export const BOARD_TASK_STATUSES: readonly CliBoardTaskStatus[] = [
  "waiting",
  "ready",
  "running",
  "succeeded",
  "failed",
  "blocked",
  "cancelled",
];

export const BOARD_DISPATCH_STATUS_LABEL: Record<CliBoardDispatchStatus, string> = {
  running: "派活中",
  reviewing: "待验收",
  needs_user: "待你决定",
  accepted: "已验收",
  cancelled: "已取消",
};

export const BOARD_RUN_STATUS_LABEL: Record<CliTeamRunStatus, string> = {
  active: "进行中",
  paused: "已暂停",
  finished: "已结束",
  cancelled: "已取消",
};

export const BOARD_TASK_STATUS_LABEL: Record<CliBoardTaskStatus, string> = {
  waiting: "等待中",
  ready: "就绪",
  running: "进行中",
  succeeded: "成功",
  failed: "失败",
  blocked: "阻塞",
  cancelled: "已取消",
};

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null;
}

function nonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

function validLinkId(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 128 && value.trim() === value;
}

function nonNegativeNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

function nonNegativeInt(value: unknown): number | null {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

function isDispatchStatus(value: unknown): value is CliBoardDispatchStatus {
  return typeof value === "string" && (BOARD_DISPATCH_STATUSES as readonly string[]).includes(value);
}

function isTaskStatus(value: unknown): value is CliBoardTaskStatus {
  return typeof value === "string" && (BOARD_TASK_STATUSES as readonly string[]).includes(value);
}

function isRunStatus(value: unknown): value is CliTeamRunStatus {
  return typeof value === "string" && (CLI_TEAM_RUN_STATUSES as readonly string[]).includes(value);
}

/** Parses one dispatch row; drops malformed rows rather than rejecting the whole board. */
export function parseBoardDispatch(value: unknown): CliBoardDispatch | null {
  const row = asRecord(value);
  if (!row) return null;
  const id = nonEmptyString(row.id);
  const botId = nonEmptyString(row.botId);
  const title = nonEmptyString(row.title);
  if (!id || !botId || typeof row.botName !== "string" || !title) return null;
  if (!isCliKey(row.sessionKey) || !isDispatchStatus(row.status)) return null;
  const reworkCount = nonNegativeInt(row.reworkCount);
  const createdAt = nonNegativeNumber(row.createdAt);
  const updatedAt = nonNegativeNumber(row.updatedAt);
  if (reworkCount === null || createdAt === null || updatedAt === null) return null;
  if (row.doneWhen !== undefined && !Array.isArray(row.doneWhen)) return null;
  const doneWhen = Array.isArray(row.doneWhen)
    ? row.doneWhen.map(nonEmptyString).filter((item): item is string => item !== null)
    : [];
  const question = nonEmptyString(row.question);
  const teamRunIds = Array.isArray(row.teamRunIds)
    ? row.teamRunIds.map(nonEmptyString).filter((id): id is string => id !== null) : [];
  const teamRunId = teamRunIds.at(-1) ?? nonEmptyString(row.teamRunId);
  return {
    id,
    botId,
    botName: row.botName.trim() || botId,
    sessionKey: row.sessionKey,
    title,
    status: row.status,
    reworkCount,
    doneWhen,
    checks: parseDispatchChecks(row.checks),
    ...(teamRunIds.length ? { teamRunIds } : {}),
    ...(question ? { question } : {}),
    ...(teamRunId ? { teamRunId } : {}),
    createdAt,
    updatedAt,
  };
}

/** Parses one task row inside a collaboration run; drops malformed rows individually. */
export function parseBoardTask(value: unknown): CliBoardTask | null {
  const row = asRecord(value);
  if (!row) return null;
  const id = nonEmptyString(row.id);
  const title = nonEmptyString(row.title);
  if (!id || !title || !isTaskStatus(row.status)) return null;
  if (row.runId !== undefined && !validLinkId(row.runId)) return null;
  if (row.dispatchId !== undefined && !validLinkId(row.dispatchId)) return null;
  let sessionKey: CliSessionKey | null;
  if (row.sessionKey === null || row.sessionKey === undefined) {
    sessionKey = null;
  } else if (isCliKey(row.sessionKey)) {
    sessionKey = row.sessionKey;
  } else {
    return null;
  }
  if (row.after !== undefined && !Array.isArray(row.after)) return null;
  const after = Array.isArray(row.after)
    ? row.after.map(nonEmptyString).filter((entry): entry is string => entry !== null)
    : [];
  const rounds = row.rounds === undefined ? 0 : nonNegativeInt(row.rounds);
  const updatedAt = nonNegativeNumber(row.updatedAt);
  if (rounds === null || updatedAt === null) return null;
  const role = nonEmptyString(row.role);
  const workerName = nonEmptyString(row.workerName);
  const rawNote = nonEmptyString(row.note);
  const note = rawNote ? rawNote.slice(0, BOARD_NOTE_MAX) : null;
  return {
    id,
    ...(row.runId ? { runId: row.runId } : {}),
    ...(row.dispatchId ? { dispatchId: row.dispatchId } : {}),
    title,
    ...(role ? { role } : {}),
    status: row.status,
    ...(workerName ? { workerName } : {}),
    sessionKey,
    after,
    ...(note ? { note } : {}),
    rounds,
    updatedAt,
  };
}

/** Parses one collaboration run row; drops bad tasks inside it without dropping valid siblings. */
export function parseBoardRun(value: unknown): CliBoardRun | null {
  const row = asRecord(value);
  if (!row) return null;
  const id = nonEmptyString(row.id);
  const title = nonEmptyString(row.title);
  if (!id || !title || !isCliKey(row.leadKey) || !isRunStatus(row.status)) return null;
  if (!Array.isArray(row.tasks)) return null;
  const createdAt = nonNegativeNumber(row.createdAt);
  const updatedAt = nonNegativeNumber(row.updatedAt);
  if (createdAt === null || updatedAt === null) return null;
  const dispatchId = row.dispatchId;
  if (dispatchId !== undefined && !validLinkId(dispatchId)) return null;
  const tasks = row.tasks.map(parseBoardTask).filter((task): task is CliBoardTask =>
    !!task && (!task.runId || task.runId === id) && (!task.dispatchId || task.dispatchId === dispatchId));
  const summary = nonEmptyString(row.summary);
  const heldCount = nonNegativeInt(row.heldCount);
  const finishedAt = nonNegativeNumber(row.finishedAt);
  return {
    id,
    ...(dispatchId ? { dispatchId } : {}),
    leadKey: row.leadKey,
    title,
    status: row.status,
    ...(summary ? { summary } : {}),
    ...(heldCount && heldCount > 0 ? { heldCount } : {}),
    tasks,
    createdAt,
    updatedAt,
    ...(finishedAt !== null ? { finishedAt } : {}),
  };
}

/** Parses a `GET /api/cli-agents/board` response, dropping bad entries rather than failing the whole payload. */
export function parseBoard(value: unknown): CliBoard {
  const root = asRecord(value);
  if (!root) return { dispatches: [], runs: [], at: 0 };
  const dispatches = Array.isArray(root.dispatches)
    ? root.dispatches.map(parseBoardDispatch).filter((entry): entry is CliBoardDispatch => entry !== null).slice(0, BOARD_MAX_DISPATCHES)
    : [];
  const runs = Array.isArray(root.runs)
    ? root.runs.map(parseBoardRun).filter((entry): entry is CliBoardRun => entry !== null).slice(0, BOARD_MAX_RUNS)
    : [];
  const at = nonNegativeNumber(root.at) ?? 0;
  return { dispatches, runs, at };
}

export function isDispatchOpen(status: CliBoardDispatchStatus): boolean {
  return status === "running" || status === "reviewing" || status === "needs_user";
}

export function isBoardRunOpen(status: CliTeamRunStatus): boolean {
  return isRunLive(status);
}

export interface BoardSectionData {
  dispatches: CliBoardDispatch[];
  runs: CliBoardRun[];
}

export interface SplitBoard {
  active: BoardSectionData;
  ended: BoardSectionData;
  activeCount: number;
}

/** Splits board entries into active ("进行中") and ended ("已结束"), preserving Core's sort order. */
export function splitBoard(board: Pick<CliBoard, "dispatches" | "runs">): SplitBoard {
  const activeDispatches: CliBoardDispatch[] = [];
  const endedDispatches: CliBoardDispatch[] = [];
  for (const dispatch of board.dispatches) {
    if (isDispatchOpen(dispatch.status)) activeDispatches.push(dispatch);
    else endedDispatches.push(dispatch);
  }
  const activeRuns: CliBoardRun[] = [];
  const endedRuns: CliBoardRun[] = [];
  for (const run of board.runs) {
    if (isBoardRunOpen(run.status)) activeRuns.push(run);
    else endedRuns.push(run);
  }
  return {
    active: { dispatches: activeDispatches, runs: activeRuns },
    ended: { dispatches: endedDispatches, runs: endedRuns },
    activeCount: activeDispatches.length + activeRuns.length,
  };
}

/** Resolves a task's `after` dependency ids into titles within the same run (falling back to the id if absent). */
export function resolveTaskDependencies(
  task: Pick<CliBoardTask, "after">,
  tasks: readonly Pick<CliBoardTask, "id" | "title">[],
): string[] {
  if (!task.after.length) return [];
  const byId = new Map(tasks.map((entry) => [entry.id, entry.title]));
  const seen = new Set<string>();
  const titles: string[] = [];
  for (const depId of task.after) {
    if (seen.has(depId)) continue;
    seen.add(depId);
    titles.push(byId.get(depId) ?? depId);
  }
  return titles;
}

/** Formats the secondary waiting line ("等 A、B") for a waiting task with dependencies. */
export function formatWaitingDependencies(
  task: Pick<CliBoardTask, "status" | "after">,
  tasks: readonly Pick<CliBoardTask, "id" | "title">[],
): string | null {
  if (task.status !== "waiting" || !task.after.length) return null;
  const titles = resolveTaskDependencies(task, tasks);
  return titles.length ? `等 ${titles.join("、")}` : null;
}

/** Indexes dispatches by their linked `teamRunId` so a collaboration card can name the driving dispatch. */
export function dispatchByTeamRun(dispatches: readonly CliBoardDispatch[], runs: readonly CliBoardRun[] = []): Map<string, CliBoardDispatch> {
  const byRun = new Map<string, CliBoardDispatch>();
  for (const dispatch of dispatches) {
    const ids = dispatch.teamRunIds ?? (dispatch.teamRunId ? [dispatch.teamRunId] : []);
    for (const id of ids) {
      const existing = byRun.get(id);
      if (!existing || (isDispatchOpen(dispatch.status) && !isDispatchOpen(existing.status)) ||
          (isDispatchOpen(dispatch.status) === isDispatchOpen(existing.status) && dispatch.updatedAt > existing.updatedAt)) {
        byRun.set(id, dispatch);
      }
    }
  }
  // An explicit run link takes precedence over a legacy association by time.
  // A dispatch outside the board window must not be replaced with another one.
  const byId = new Map(dispatches.map(dispatch => [dispatch.id, dispatch]));
  for (const run of runs) {
    if (!run.dispatchId) continue;
    const source = byId.get(run.dispatchId);
    if (source) byRun.set(run.id, source);
    else byRun.delete(run.id);
  }
  return byRun;
}

/** Finds the collaboration run linked to a dispatch via `teamRunId`, if present on the board. */
export function teamRunForDispatch(
  dispatch: Pick<CliBoardDispatch, "teamRunId"> & Partial<Pick<CliBoardDispatch, "id">>,
  runs: readonly CliBoardRun[],
): CliBoardRun | undefined {
  const latest = runs.find(run => run.id === dispatch.teamRunId);
  if (latest && (!latest.dispatchId || latest.dispatchId === dispatch.id)) return latest;
  return dispatch.id ? runs.find(run => run.dispatchId === dispatch.id) : undefined;
}

/** Concise Chinese relative time label for a millisecond timestamp. */
export function formatRelativeTime(ts: number, now: number): string {
  if (!Number.isFinite(ts) || ts <= 0) return "";
  const deltaMs = Math.max(0, now - ts);
  const mins = Math.floor(deltaMs / 60_000);
  if (mins < 1) return "刚刚";
  if (mins < 60) return `${mins} 分钟前`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs} 小时前`;
  return `${Math.floor(hrs / 24)} 天前`;
}
