// One piece of work a Bot handed to NexAgent, with everyone working on it. Core joins the dispatch, the session that
// leads it, that session's `nex` workers and whatever waits for the user, so clients draw one card and never join these.
import type { CliEngine, CliRequestView, CliSessionKey } from "./cli-agents.ts";
import type { CliDispatchWireStatus } from "./cli-dispatch.ts";
import type { CliTeamReviewView, CliTeamStopReason, CliTeamWorkerStatus } from "./cli-team.ts";
import type { AskOption } from "./task-asks.ts";

export type BotCollaborationStatus = CliDispatchWireStatus;

/** Who directs the workers. Only sessions do today; `bot` is reserved so clients need no change later. */
export type BotCollaborationLead =
  | { type: "session"; sessionKey: CliSessionKey }
  | { type: "bot"; botId: string; conversationId: string };

export interface BotCollaborationMember extends CliTeamReviewView {
  /** `lead`, or the worker's name in the run (agy-1). Unique within a collaboration. */
  name: string;
  lead: boolean;
  engine: CliEngine;
  role: string;
  sessionKey: CliSessionKey | null;
  status: CliTeamWorkerStatus;
  /** Historical reviewer, no longer responsible for current work. */
  replaced?: boolean;
  /** One line of activity or latest result. The lead may fall back to the Bot’s title. Empty if unavailable. */
  activity: string;
  /** Times this member's work was sent back or repeated, starting at 1. */
  round: number;
  /** Problems in a reviewer's latest report. Absent for anyone else. */
  findings?: number;
  /** When Core last saw this member do or report something. Never the time of the query. */
  seenAt?: number;
  stop?: CliTeamStopReason;
  handedTo?: string;
  takenFrom?: string;
  canHandoff?: boolean;
  runId?: string;
}

/** One turn of the relay: somebody wrote, reviewed, fixed or decided. Built by Core from the recorded
 * assignments, so every client shows the same history in the same words. */
export interface BotCollaborationStep {
  /** Stable across refreshes and unique within the collaboration. */
  id: string;
  /** `BotCollaborationMember.name` of whoever did it. */
  member: string;
  engine: CliEngine;
  /** `lead` is the leading session deciding or checking the result itself. */
  kind: "work" | "fix" | "review" | "lead";
  state: "active" | "waiting" | "done" | "failed" | "stopped";
  /** A few plain words, such as 写好了, 提了 2 处, 改好了, 复查中. */
  label: string;
  /** Started while the previous step was still going, so no arrow joins the two. */
  parallel?: boolean;
  startedAt: number;
  endedAt: number | null;
}

/** A picture kept at `/api/cli-agents/images/<id>`. */
export interface BotCollaborationShot { id: string; width: number; height: number }
export interface BotCollaborationShots {
  /** The place it shows, such as 首页. Unique within the collaboration. */
  name: string;
  /** Absent for something new. */
  before?: BotCollaborationShot;
  after?: BotCollaborationShot;
  /** From an earlier round: the work went on and brought no new picture of this place yet. */
  outdated?: boolean;
}

export interface BotCollaboration {
  /** The dispatch ID; the chat's `cli-dispatch-start:<id>` message is where the card belongs. */
  id: string;
  botId: string;
  title: string;
  status: BotCollaborationStatus;
  /** Older responses may only reflect the result in the lead member's status. */
  resultReason?: string | null;
  result_reason?: string | null;
  reason?: string | null;
  lead: BotCollaborationLead;
  /** The lead first, then workers in the order they joined. */
  members: BotCollaborationMember[];
  /** Permissions and questions on any member's session that only the user can answer, oldest first. */
  requests: CliRequestView[];
  /** What the Bot asked the user, while `needs_user`. */
  question: string | null;
  /** Names the current question, so an answer to an earlier one is refused. Present with `question`. */
  questionId?: string;
  /** Two to four choices for `question`, the Bot's recommendation first. Absent when only free text fits. */
  options?: AskOption[];
  /** The user's latest answer through the card. `pending` while the Bot has yet to act on it: nothing waits for the user then. */
  answer?: { text: string; at: number; pending: boolean };
  /** The relay so far, oldest first. Absent from an older Core. */
  steps?: BotCollaborationStep[];
  /** What is already planned after the running step, as one plain line: "AGY 补压测". */
  next?: string;
  changes: { files: number; additions: number; deletions: number } | null;
  /** What the change looks like, up to three places. Absent when nothing visible changed or no picture could be taken. */
  shots?: BotCollaborationShots[];
  createdAt: number;
  endedAt: number | null;
  /** Started from a group: the lead's message there is where the card belongs, and the private chat shows none. */
  group?: { id: string; messageId: string };
}

/** Every Bot's open work, then the most recently ended work of the chat on screen. */
export interface BotCollaborationList {
  collaborations: BotCollaboration[];
}

/** `POST /api/bots/collaborations/decide`: the owner answers the Bot's question on the card. The same answer sent
 * twice is one message; a different one, or an outdated `questionId`, is refused with 409. */
export interface BotCollaborationDecision {
  id: string;
  questionId: string;
  /** An option's label, or the user's own words. */
  answer: string;
}
export const BOT_DECISION_MAX = 1000;

/** A role the Bot fills when the user does not name anyone. */
export interface BotTeamRole {
  role: string;
  engine: CliEngine;
  model: string;
  effort: string;
}
export const BOT_TEAM_ROLES_MAX = 6;
export const BOT_TEAM_LEAD_ROLE = "把关";
export const BOT_TEAM_ROLE_NAMES = [BOT_TEAM_LEAD_ROLE, "实现", "审查"] as const;
