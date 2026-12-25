// Task overview ("任务") of the Agent area: Bot dispatches and collaboration runs in one list.
// `GET /api/cli-agents/board` answers a `CliBoard`; owner-only like the other cli-agents routes.
// Pure TypeScript with no Node or DOM APIs so Core and the Web UI share it.
import type { CliRequestKind, CliSessionKey } from "./cli-agents.ts";
import type { DispatchCheck } from "./cli-dispatch.ts";
import type { CliDispatchLink, CliTeamRunStatus } from "./cli-team.ts";

export type CliBoardDispatchStatus = "running" | "reviewing" | "needs_user" | "accepted" | "cancelled";
export type CliBoardTaskStatus = "waiting" | "ready" | "running" | "succeeded" | "failed" | "blocked" | "cancelled";
export type CliBoardWaitingKind = "request" | "decide" | "error";

/** One online, visible session waiting on the user: pending request card, dispatch decision, or unseen turn error. */
export type CliBoardWaitingItem = CliBoardWaitingBase & (
  | { singleChoice?: boolean; options?: string[] }
  | { singleChoice?: false; options?: import("./task-asks.ts").AskOption[] }
);
interface CliBoardWaitingBase {
  /** Stable id for this waiting item; changes when a new request or dispatch replaces it. */
  id: string;
  sessionKey: CliSessionKey;
  sessionTitle: string;
  /** Verbatim summary/prompt for the user: tool + summary, first question, dispatch question, or error summary. */
  text: string;
  /** Core epoch ms when the item started waiting. */
  since: number;
  /** Present when `kind === "request"` is backed by a pending request in `hub.requests`. */
  requestId?: string;
  /** Pending request kind (`permission`, `question`, `secret-fill`, `secret-reveal`). */
  requestKind?: CliRequestKind;
  /** Tool name of a pending request. */
  tool?: string;
  /** Untruncated first question text (used as the key when answering a single-choice question inline). */
  question?: string;
  /** Present on dispatch decisions. */
  questionId?: string;
  kind: CliBoardWaitingKind;
  /** Bot dispatch id when `kind === "decide"`. */
  dispatchId?: string;
}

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
  /** online, visible sessions currently waiting on the user; newest `since` first, capped at `BOARD_MAX_WAITING` */
  waiting?: CliBoardWaitingItem[];
  /** Core's clock when the board was read */
  at: number;
}

export const BOARD_RECENT_MS = 24 * 60 * 60 * 1000;
export const BOARD_MAX_DISPATCHES = 50;
export const BOARD_MAX_RUNS = 20;
export const BOARD_MAX_WAITING = 30;
export const BOARD_NOTE_MAX = 200;
export const BOARD_WAITING_TEXT_MAX = 1000;
