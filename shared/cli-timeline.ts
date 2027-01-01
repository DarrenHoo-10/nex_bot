import type { CliSessionKey, CliSessionState } from "./cli-agents.ts";

export const DAY_MS = 86_400_000;
export const HOUR_MS = 3_600_000;
export const TURN_BYTES = 4096;

export interface TurnDigest {
  turnId: string;
  startedAt: number;
  endedAt: number | null;
  outcome: "open" | "end" | "error" | "interrupted";
  prompt: string;
  reply: string;
  /** First meaningful sentence of the full final reply (<= 120 chars), extracted before tail slicing. */
  replyLead?: string;
  plan: { done: string[]; doing: string | null; completed: number; total: number };
  events: { ts: number; kind: "commit" | "push"; label: string }[];
  tools: [string, number][];
}

export interface TimelineSegment {
  id: string;
  s: number;
  e: number;
  kind: "run" | "wait";
  outcome: TurnDigest["outcome"];
  plan?: Pick<TurnDigest["plan"], "done" | "doing">;
  prompt?: string;
  reply?: string;
  events?: TurnDigest["events"];
}
export interface SessionSummary { goal: string; done: string[]; now: string; next: string }
export interface SavedSessionSummary extends SessionSummary { generatedAt: number }
export interface TimelineRow {
  summary?: SavedSessionSummary;
  key: CliSessionKey;
  title: string;
  state: CliSessionState;
}
export interface HourRow extends TimelineRow {
  online: boolean;
  waitingFor?: string;
  hasLedger: boolean;
  turns: TimelineSegment[];
}
export interface DayRow extends TimelineRow {
  days: { date: string; turns: number; activeMs: number }[];
}
export type CliTimeline =
  | { level: "hours"; summaryModel?: string | null; now: number; sessions: HourRow[] }
  | { level: "days"; summaryModel?: string | null; now: number; days: string[]; sessions: DayRow[] };

export function shanghaiDate(ts: number) {
  return new Date(ts + 8 * HOUR_MS).toISOString().slice(0, 10);
}
export function dayStart(date: string) {
  return Date.parse(date + "T00:00:00+08:00");
}
