// Task overview ("任务") of the Agent area: Bot dispatches and collaboration runs in one list.
// `GET /api/cli-agents/board` answers a `CliBoard`; owner-only like the other cli-agents routes.
// Pure TypeScript with no Node or DOM APIs so Core and the Web UI share it.
import type { CliSessionKey } from "./cli-agents.ts";
import type { DispatchCheck } from "./cli-dispatch.ts";
import type { CliDispatchLink, CliTeamRunStatus } from "./cli-team.ts";

export type CliBoardDispatchStatus = "running" | "reviewing" | "needs_user" | "accepted" | "cancelled";
export type CliBoardTaskStatus = "waiting" | "ready" | "running" | "succeeded" | "failed" | "blocked" | "cancelled";

/** Open dispatches always; accepted and cancelled ones while they ended within `BOARD_RECENT_MS`. */
export interface CliBoardDispatch {
  id: string;
  botId: string;
  botName: string;
  sessionKey: CliSessionKey;
  title: string;
  status: CliBoardDispatchStatus;
  reworkCount: number;
  doneWhen: string[];
  checks: DispatchCheck[];
  /** what the Bot asked the user, while `needs_user` */
  question?: string;
  /** All explicitly linked runs, in launch order. Older snapshots supplied just teamRunId. */
  teamRunIds?: string[];
  /** The latest linked run, or the overlapping run inferred for pre-101 dispatches. */
  teamRunId?: string;
  createdAt: number;
  updatedAt: number;
}

export interface CliBoardTask extends CliDispatchLink {
  runId?: string;
  id: string;
  title: string;
  role?: string;
  status: CliBoardTaskStatus;
  workerName?: string;
  /** the worker session, once one was started */
  sessionKey: CliSessionKey | null;
  /** ids of tasks in the same run this one waits for (Core maps the worker names `--after` stores to task ids) */
  after: string[];
  /** why it failed or is blocked, or the short result once it succeeded; at most `BOARD_NOTE_MAX` characters */
  note?: string;
  rounds: number;
  updatedAt: number;
}

/** Live runs always; finished and cancelled ones while they ended within `BOARD_RECENT_MS`. */
export interface CliBoardRun extends CliDispatchLink {
  id: string;
  leadKey: CliSessionKey;
  title: string;
  status: CliTeamRunStatus;
  summary?: string;
  /** team mail held back (status 'held'), counted like `CliTeamRunView.heldCount` */
  heldCount?: number;
  /** in creation order */
  tasks: CliBoardTask[];
  createdAt: number;
  updatedAt: number;
  finishedAt?: number;
}

export interface CliBoard {
  /** open first (needs_user, reviewing, running), then ended; newest first within each */
  dispatches: CliBoardDispatch[];
  /** live first, then ended; newest first within each */
  runs: CliBoardRun[];
  /** Core's clock when the board was read */
  at: number;
}

export const BOARD_RECENT_MS = 24 * 60 * 60 * 1000;
export const BOARD_MAX_DISPATCHES = 50;
export const BOARD_MAX_RUNS = 20;
export const BOARD_NOTE_MAX = 200;
