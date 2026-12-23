// One piece of work a Bot handed to NexAgent, with everyone working on it. Core joins the dispatch, the session that
// leads it, that session's `nex` workers and whatever waits for the user, so clients draw one card and never join these.
import type { CliEngine, CliRequestView, CliSessionKey } from "./cli-agents.ts";
import type { CliTeamReviewView, CliTeamWorkerStatus } from "./cli-team.ts";

export type BotCollaborationStatus = "running" | "reviewing" | "needs_user" | "accepted" | "cancelled";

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
  /** One plain line: what this member is doing, or its latest result. No paths, commands or Markdown. */
  activity: string;
  /** Times this member's work was sent back or repeated, starting at 1. */
  round: number;
  /** Problems in a reviewer's latest report. Absent for anyone else. */
  findings?: number;
}

export interface BotCollaboration {
  /** Native group card anchor, absent for private work. */
  group?: { id: string; messageId: string };
  /** The dispatch ID; the chat's `cli-dispatch-start:<id>` message is where the card belongs. */
  id: string;
  botId: string;
  title: string;
  status: BotCollaborationStatus;
  lead: BotCollaborationLead;
  /** The lead first, then workers in the order they joined. */
  members: BotCollaborationMember[];
  /** Permissions and questions on any member's session that only the user can answer, oldest first. */
  requests: CliRequestView[];
  /** What the Bot asked the user, while `needs_user`. */
  question: string | null;
  changes: { files: number; additions: number; deletions: number } | null;
  createdAt: number;
  endedAt: number | null;
  /** Started from a group: the lead's message there is where the card belongs, and the private chat shows none. */
  group?: { id: string; messageId: string };
}

/** Every Bot's open work, for the contact list, then the most recently ended of `groupId` or `botId`: the chat on screen. */
export interface BotCollaborationList {
  collaborations: BotCollaboration[];
}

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
