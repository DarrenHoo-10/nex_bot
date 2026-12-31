import { httpErrorText, userErrorText } from "../lib/http-errors";
import { api, str, type RecordRow } from "./api";
import { cleanGroupPreview } from "./group-discuss";
import { boardLocaleTag, boardText } from "./group-board-i18n";

export const GROUP_BOARD_OWNER_ID = "owner";
export const GROUP_BOARD_SUMMARY_MAX = 300;

export type GroupBoardScope = "group" | "work";
export type GroupBoardKind = "decision" | "finding" | "task" | "blocker";
export type GroupBoardStatus = "open" | "claimed" | "done" | "dismissed" | "superseded";
export type GroupBoardResolveStatus = "done" | "dismissed";
export type GroupBoardAction = "post" | "update" | "claim" | "renew" | "resolve" | "delete";

export const GROUP_BOARD_KINDS: readonly GroupBoardKind[] = ["task", "decision", "finding", "blocker"];

export interface GroupBoardRef { kind: string; id: string }

export interface GroupBoardEntry {
  id: string;
  kind: GroupBoardKind;
  summary: string;
  status: GroupBoardStatus;
  authorId: string;
  assigneeId?: string | null;
  version: number;
  updatedSeq: number;
  updatedAt: number;
  leaseUntil?: number | null;
  refs?: GroupBoardRef[];
}

export const GROUP_WORK_STATUSES = ["active", "waiting", "completed", "archived"] as const;
export type GroupWorkUpdateStatus = typeof GROUP_WORK_STATUSES[number];
export type GroupWorkStatus = GroupWorkUpdateStatus | "idle";

export interface GroupBoardWork {
  id: string;
  title: string;
  // Older Core versions expose only root IDs and titles for browsing.
  status?: GroupWorkStatus;
  goal?: string;
  updatedAt?: number;
}

export function isWorkUpdateStatus(status: unknown): status is GroupWorkUpdateStatus {
  return GROUP_WORK_STATUSES.some((value) => value === status);
}

function parseWork(value: unknown): GroupBoardWork | null {
  const row = asRecord(value);
  if (!row || typeof row.id !== "string" || !row.id.trim()) return null;
  return {
    id: row.id,
    title: typeof row.title === "string" ? row.title : "",
    ...(isWorkUpdateStatus(row.status) || row.status === "idle" ? { status: row.status } : {}),
    ...(typeof row.goal === "string" ? { goal: row.goal } : {}),
    ...(typeof row.updatedAt === "number" && Number.isFinite(row.updatedAt) ? { updatedAt: row.updatedAt } : {}),
  };
}

export interface GroupBoardListRequest {
  groupId: string;
  scope?: GroupBoardScope;
  workId?: string;
  afterSeq?: number;
  includeClosed?: boolean;
}

export interface GroupBoardListResponse {
  boardSeq: number;
  entries: GroupBoardEntry[];
  works?: GroupBoardWork[];
  deletedIds?: string[];
  reset?: boolean;
}

/** Merge only pages read with the same workspace, boot, scope and filter. */
export function applyBoardChanges(previous: GroupBoardListResponse | undefined, page: GroupBoardListResponse): GroupBoardListResponse {
  if (!previous || page.reset || page.boardSeq < previous.boardSeq || !page.deletedIds) return page;
  const entries = new Map(previous.entries.map((entry) => [entry.id, entry]));
  for (const id of page.deletedIds) entries.delete(id);
  for (const entry of page.entries) entries.set(entry.id, entry);
  return {
    boardSeq: page.boardSeq,
    entries: [...entries.values()].sort((a, b) => b.updatedSeq - a.updatedSeq),
    works: page.works ?? previous.works,
  };
}

export interface GroupBoardWriteRequest {
  groupId: string;
  scope?: GroupBoardScope;
  workId?: string;
  clientId: string;
  action: GroupBoardAction;
  kind?: GroupBoardKind;
  entryId?: string;
  summary?: string;
  expectedVersion?: number;
  supersedesId?: string;
  leaseMinutes?: number;
  status?: GroupBoardResolveStatus;
  refs?: GroupBoardRef[];
}

export interface GroupBoardWriteResponse {
  boardSeq: number;
  entry?: GroupBoardEntry;
}

const VALID_KINDS = new Set<string>(GROUP_BOARD_KINDS);
const VALID_STATUSES = new Set<string>(["open", "claimed", "done", "dismissed", "superseded"]);
const UNSUPPORTED_STATUSES = new Set([405, 501]);

export class GroupBoardUnsupportedError extends Error {
  readonly unsupported = true;
  constructor(message = boardText("groupBoard.unsupported")) {
    super(message);
    this.name = "GroupBoardUnsupportedError";
  }
}

export function errorStatus(error: unknown): number | undefined {
  const status = error && typeof error === "object" && "status" in error ? (error as { status?: unknown }).status : undefined;
  return typeof status === "number" ? status : undefined;
}

export function isBoardUnsupportedError(error: unknown, scope: GroupBoardScope = "group"): boolean {
  if (error instanceof GroupBoardUnsupportedError) return true;
  const status = errorStatus(error);
  if (status !== undefined && UNSUPPORTED_STATUSES.has(status)) return true;
  if (status === 404) {
    const message = error instanceof Error ? error.message.trim() : "";
    if (!message || message === httpErrorText(404)) return true;
    if (scope === "group" && !/[\u3400-\u9fff]/.test(message)) return true;
  }
  return false;
}

export const isBoardConflictError = (error: unknown) => errorStatus(error) === 409;
export const isBoardNotFoundError = (error: unknown) => errorStatus(error) === 404 && !isBoardUnsupportedError(error, "work");
export const isEntryActive = (entry: Pick<GroupBoardEntry, "status">) => entry.status === "open" || entry.status === "claimed";
export const charCount = (text: string) => [...text].length;

const asRecord = (value: unknown): Record<string, unknown> | null =>
  value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : null;

function parseEntry(value: unknown): GroupBoardEntry | null {
  const row = asRecord(value);
  if (
    !row ||
    typeof row.id !== "string" || !row.id ||
    typeof row.kind !== "string" || !VALID_KINDS.has(row.kind) ||
    typeof row.summary !== "string" ||
    typeof row.status !== "string" || !VALID_STATUSES.has(row.status) ||
    typeof row.authorId !== "string" ||
    typeof row.version !== "number" || !Number.isFinite(row.version) ||
    typeof row.updatedSeq !== "number" || !Number.isFinite(row.updatedSeq) ||
    typeof row.updatedAt !== "number" || !Number.isFinite(row.updatedAt)
  ) return null;
  const refs = Array.isArray(row.refs)
    ? row.refs.map(asRecord)
      .filter((r): r is Record<string, unknown> => Boolean(r && typeof r.kind === "string" && r.kind.trim() && typeof r.id === "string" && r.id.trim()))
      .map((r) => ({ kind: r.kind as string, id: r.id as string }))
    : undefined;
  return {
    id: row.id,
    kind: row.kind as GroupBoardKind,
    summary: row.summary,
    status: row.status as GroupBoardStatus,
    authorId: row.authorId,
    assigneeId: typeof row.assigneeId === "string" ? row.assigneeId : null,
    version: row.version,
    updatedSeq: row.updatedSeq,
    updatedAt: row.updatedAt,
    leaseUntil: typeof row.leaseUntil === "number" && Number.isFinite(row.leaseUntil) ? row.leaseUntil : null,
    ...(refs?.length ? { refs } : {}),
  };
}

function scopeFields(groupId: string, scope?: GroupBoardScope, workId?: string): Record<string, unknown> {
  return scope === "work" && workId ? { groupId, scope: "work", workId } : { groupId, scope: "group" };
}

export async function listGroupBoard(input: GroupBoardListRequest, signal?: AbortSignal): Promise<GroupBoardListResponse> {
  const body: Record<string, unknown> = {
    ...scopeFields(input.groupId, input.scope, input.workId),
    ...(typeof input.afterSeq === "number" && Number.isFinite(input.afterSeq) ? { afterSeq: input.afterSeq } : {}),
    ...(input.includeClosed !== undefined ? { includeClosed: input.includeClosed } : {}),
  };
  const row = asRecord(await api<unknown>("groups/board/list", body, signal));
  if (!row || typeof row.boardSeq !== "number" || !Number.isFinite(row.boardSeq) || !Array.isArray(row.entries)) {
    throw new GroupBoardUnsupportedError();
  }
  const works = Array.isArray(row.works)
    ? row.works.map(parseWork).filter((work): work is GroupBoardWork => work !== null)
    : undefined;
  return {
    boardSeq: row.boardSeq,
    entries: row.entries.map(parseEntry).filter((item): item is GroupBoardEntry => item !== null),
    deletedIds: Array.isArray(row.deletedIds) ? row.deletedIds.filter((id): id is string => typeof id === "string") : undefined,
    reset: row.reset === true,
    ...(works !== undefined ? { works } : {}),
  };
}

/** Work boards have their own cursor. Only a full group read refreshes the picker. */
export async function loadBoardPage(input: GroupBoardListRequest, signal?: AbortSignal): Promise<GroupBoardListResponse> {
  const page = await listGroupBoard(input, signal);
  if (input.scope !== "work" || page.works || (input.afterSeq !== undefined && !page.reset)) return page;
  const group = await listGroupBoard({ groupId: input.groupId }, signal);
  return { ...page, works: group.works };
}

export async function updateGroupWork(input: {
  groupId: string; workId: string; status: GroupWorkUpdateStatus; clientId: string;
}): Promise<void> {
  const row = asRecord(await api<unknown>("groups/work", { ...input, action: "update" }));
  if (row?.ok !== true || row.workId !== input.workId) throw new Error(boardText("groupBoard.work.updateFailed"));
}

export async function writeGroupBoard(input: GroupBoardWriteRequest): Promise<GroupBoardWriteResponse> {
  const body: Record<string, unknown> = {
    ...scopeFields(input.groupId, input.scope, input.workId),
    clientId: input.clientId,
    action: input.action,
    ...(input.kind !== undefined ? { kind: input.kind } : {}),
    ...(input.entryId !== undefined ? { entryId: input.entryId } : {}),
    ...(input.summary !== undefined ? { summary: input.summary } : {}),
    ...(input.expectedVersion !== undefined ? { expectedVersion: input.expectedVersion } : {}),
    ...(input.supersedesId !== undefined ? { supersedesId: input.supersedesId } : {}),
    ...(input.leaseMinutes !== undefined ? { leaseMinutes: input.leaseMinutes } : {}),
    ...(input.status !== undefined ? { status: input.status } : {}),
    ...(input.refs !== undefined ? { refs: input.refs } : {}),
  };
  const row = asRecord(await api<unknown>("groups/board/write", body));
  if (!row || typeof row.boardSeq !== "number" || !Number.isFinite(row.boardSeq)) {
    throw new GroupBoardUnsupportedError();
  }
  const entry = row.entry !== undefined ? parseEntry(row.entry) ?? undefined : undefined;
  return { boardSeq: row.boardSeq, ...(entry ? { entry } : {}) };
}

export function boardErrorText(error: unknown, fallback: string, scope: GroupBoardScope = "group"): string {
  if (isBoardUnsupportedError(error, scope)) return boardText("groupBoard.unsupported");
  if (isBoardConflictError(error)) {
    const raw = error instanceof Error ? error.message.trim() : "";
    const conflict = boardText("groupBoard.conflictRefreshed");
    return raw && raw !== httpErrorText(409) && /[\u3400-\u9fff]/.test(raw) ? userErrorText(error, conflict) : conflict;
  }
  return userErrorText(error, fallback);
}

export function actorDisplayName(actorId: string, bots: readonly RecordRow[], ownerInitial: string): string {
  if (actorId === GROUP_BOARD_OWNER_ID) return ownerInitial.trim() || boardText("groupBoard.owner");
  const bot = bots.find((item) => str(item.id) === actorId);
  return (bot ? str(bot.name).trim() : "") || boardText("groupBoard.unknownAuthor");
}

export function formatWorkTitle(work: GroupBoardWork): string {
  return cleanGroupPreview(work.title) || cleanGroupPreview(work.goal ?? "") || work.title.trim()
    || boardText("groupBoard.workFallback", { id: work.id.slice(0, 8) });
}

export function formatBoardTime(timestamp: number, now = Date.now()): string {
  if (!timestamp) return "";
  const delta = now - timestamp;
  if (delta >= 0 && delta < 60_000) return boardText("groupBoard.justNow");
  if (delta >= 0 && delta < 3_600_000) return boardText("groupBoard.minutesAgo", { minutes: Math.floor(delta / 60_000) });
  if (delta >= 0 && delta < 86_400_000) return boardText("groupBoard.hoursAgo", { hours: Math.floor(delta / 3_600_000) });
  const locale = boardLocaleTag();
  const date = new Date(timestamp);
  return date.toDateString() === new Date(now).toDateString()
    ? date.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" })
    : date.toLocaleDateString(locale, { month: "numeric", day: "numeric" });
}

export function formatLeaseRemaining(leaseUntil: number | null | undefined, now = Date.now()): string | null {
  if (!leaseUntil) return null;
  const leftMs = leaseUntil - now;
  if (leftMs <= 0) return boardText("groupBoard.leaseExpired");
  const minutes = Math.ceil(leftMs / 60_000);
  return minutes <= 1 ? boardText("groupBoard.leaseSoon") : boardText("groupBoard.leaseMinutes", { minutes });
}

export function safeExternalUrl(raw: string): string | null {
  try {
    const parsed = new URL(raw);
    if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || parsed.username || parsed.password) return null;
    return parsed.href;
  } catch {
    return null;
  }
}

export function refDisplayLabel(ref: GroupBoardRef): string {
  if (ref.kind === "message") return boardText("groupBoard.refMessage");
  if (ref.kind === "entry") return boardText("groupBoard.refEntry");
  if (ref.kind === "url") {
    try { return new URL(ref.id).host || boardText("groupBoard.refUrl"); } catch { return boardText("groupBoard.refUrl"); }
  }
  return ref.kind;
}
