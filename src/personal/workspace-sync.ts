import type { RecordRow, State } from "./api";

type Sync = State["sync"];

export type HistoryWindow = {
  botId: string; key: string; messages: RecordRow[]; sync: Sync;
  olderEnd?: boolean; incomplete?: boolean; refreshFrom?: number;
  /** True when this window reaches the conversation's latest message tail (no newer messages after it). */
  atLatestTail?: boolean;
  /** Kept through a privacy update and not read again yet. */
  unverified?: boolean;
};

/** Stable workspace identity: prefers isolated `workspaceCoreId` over shared public `coreId` in multi-account Cores. */
export function syncWorkspaceId(sync: Sync | undefined): string {
  return sync?.workspaceCoreId || sync?.coreId || "";
}

function sameWorkspace(first: Sync, second: Sync) {
  return !!first.coreId && first.coreId === second.coreId && syncWorkspaceId(first) === syncWorkspaceId(second);
}

export function sameDurableHistory(first: Sync | undefined, second: Sync) {
  return !!first && sameWorkspace(first, second) && first.privacyEpoch === second.privacyEpoch;
}

export function sameHistory(first: Sync | undefined, second: Sync) {
  return sameDurableHistory(first, second) && first?.bootId === second.bootId;
}

/** True when `candidate` is strictly behind `current` on the same workspace (e.g. a late SSE frame or HTTP response). */
export function isOlderSync(candidate: Sync, current: Sync): boolean {
  if (!sameWorkspace(candidate, current)) return false;
  if (candidate.privacyEpoch !== current.privacyEpoch) return candidate.privacyEpoch < current.privacyEpoch;
  if (candidate.cursor !== current.cursor) return candidate.cursor < current.cursor;
  if (candidate.bootId === current.bootId && candidate.revision !== undefined && current.revision !== undefined) {
    return candidate.revision < current.revision;
  }
  return false;
}

/** True when the active SSE stream explicitly signals a legal rewind (e.g. Core DB restore on a new bootId). */
export function isExplicitRewindEvent(candidate: Sync & { reset?: boolean }, current: Sync): boolean {
  if (!candidate.reset || !sameWorkspace(candidate, current)) return false;
  const bootChanged = candidate.bootId !== current.bootId;
  const legacy = candidate.revision === undefined;
  if (!bootChanged && !legacy) return false;
  return candidate.cursor < current.cursor || candidate.privacyEpoch < current.privacyEpoch;
}

/** Appends only unseen messages with strictly higher seq (or unseen id when unsequenced), preserving existing order. */
export function mergeHistoryMessages(existing: readonly RecordRow[], incoming: readonly RecordRow[]): RecordRow[] {
  if (!incoming.length) return existing as RecordRow[];
  let lastSeq = Number(existing.at(-1)?.seq ?? 0);
  const seenIds = new Set(existing.map((row) => String(row.id ?? "")).filter(Boolean));
  const added: RecordRow[] = [];
  for (const row of incoming) {
    const seq = Number(row.seq ?? 0);
    const rowId = String(row.id ?? "");
    if (rowId && seenIds.has(rowId)) continue;
    if (lastSeq > 0 && seq > 0 && seq <= lastSeq) continue;
    if (seq > 0) lastSeq = seq;
    if (rowId) seenIds.add(rowId);
    added.push(row);
  }
  return added.length ? [...existing, ...added] : (existing as RecordRow[]);
}

/** A snapshot whose tail moved backwards requires a fresh page, even if the privacy epoch is unchanged. */
export function canAppendHistory(cached: HistoryWindow | undefined, key: string, next: Pick<State, "sync" | "historySeq">): cached is HistoryWindow {
  return cached?.key === key && sameDurableHistory(cached.sync, next.sync) && cached.sync.cursor <= next.sync.cursor
    && (next.historySeq === undefined || Number(cached.messages.at(-1)?.seq ?? 0) <= next.historySeq);
}

/** Sent on `window` when content was withdrawn; `detail` lists the message IDs known to be gone. */
export const PRIVACY_CHANGE = "nex-privacy-change";

/** The same workspace withdrew some content: refresh in place. Anything else that breaks the history rebuilds the workspace. */
export function isPrivacyUpdate(previous: Sync, next: Sync) {
  return sameWorkspace(previous, next) && previous.privacyEpoch < next.privacyEpoch;
}

// Workspace rows are flat except for small records such as a job's latest report.
function sameFields(a: unknown, b: unknown, depth = 1): boolean {
  if (a === b) return true;
  if (!depth || !a || !b || typeof a !== "object" || typeof b !== "object" || Array.isArray(a) !== Array.isArray(b)) return false;
  const left = a as Record<string, unknown>, right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  if (keys.length !== Object.keys(right).length) return false;
  for (const key of keys) {
    if (left[key] !== right[key] && !sameFields(left[key], right[key], depth - 1)) return false;
    if (left[key] === undefined && !Object.hasOwn(right, key)) return false;
  }
  return true;
}

function reuseRows<T extends unknown[] | undefined>(previous: T, next: T): T {
  if (previous === next || !previous || !next || previous.length !== next.length) return next;
  for (let i = 0; i < next.length; i++) {
    if (!sameFields(previous[i], next[i], 2)) return next;
  }
  return previous;
}

export function reuseWorkspaceRows(previous: State | undefined, next: State): State {
  if (!previous || previous === next || !sameHistory(previous.sync, next.sync)) return next;
  return {
    ...next,
    bots: reuseRows(previous.bots, next.bots),
    tasks: reuseRows(previous.tasks, next.tasks),
    jobs: reuseRows(previous.jobs, next.jobs),
    approvals: reuseRows(previous.approvals, next.approvals),
    approvalRules: reuseRows(previous.approvalRules, next.approvalRules),
    onlineDevices: reuseRows(previous.onlineDevices, next.onlineDevices),
    routines: reuseRows(previous.routines, next.routines),
    occurrences: reuseRows(previous.occurrences, next.occurrences),
    todoSummary: sameFields(previous.todoSummary, next.todoSummary) ? previous.todoSummary : next.todoSummary,
    userProfile: sameFields(previous.userProfile, next.userProfile, 2) ? previous.userProfile : next.userProfile,
    userAvatar: sameFields(previous.userAvatar, next.userAvatar, 2) ? previous.userAvatar : next.userAvatar,
  };
}

export function isCallRetention(previous: Sync, next: Sync) {
  const batch = next.callRetention;
  return isPrivacyUpdate(previous, next) && !!batch
    && Number.isSafeInteger(batch.since) && batch.since >= 0 && batch.since <= previous.privacyEpoch
    && Array.isArray(batch.tasks) && batch.tasks.length > 0 && batch.tasks.every(id => typeof id === "string" && !!id);
}

// These fields are projected from tool calls, not from the durable message body.
const callFields = ["tool_steps", "asks", "references", "todo", "todos", "stream_progress"];

export function expireCallDetails(previous: Sync, next: Sync) {
  // After a missed batch the latest task IDs alone cannot bound the affected rows.
  const tasks = previous.privacyEpoch + 1 === next.privacyEpoch ? new Set(next.callRetention?.tasks) : undefined;
  const scrub = (messages: RecordRow[]) => {
    let result = messages;
    for (const [index, row] of messages.entries()) {
      if (tasks && !tasks.has(String(row.task_id))) continue;
      if (!callFields.some(field => field in row)) continue;
      if (result === messages) result = messages.slice();
      const clean = { ...row };
      for (const field of callFields) delete clean[field];
      result[index] = clean;
    }
    return result;
  };
  const update = (entry: HistoryWindow): HistoryWindow => {
    const messages = scrub(entry.messages);
    const changed = messages.findIndex((row, index) => row !== entry.messages[index]);
    const refreshFrom = changed < 0 ? entry.refreshFrom : Math.min(entry.refreshFrom ?? Infinity, Number(messages[changed].seq));
    return { ...entry, messages, refreshFrom, sync: { ...entry.sync, privacyEpoch: next.privacyEpoch } };
  };
  return { scrub, update };
}

/** Hides withdrawn messages at once and marks the rest of each window for a quiet reload, since any row may have changed. */
export function refreshHistory(previous: Sync, next: Sync) {
  const removed = new Set((next.removed ?? []).filter(entry => entry.epoch > previous.privacyEpoch).flatMap(entry => entry.ids));
  const scrub = (messages: RecordRow[]) =>
    messages.some(row => removed.has(String(row.id))) ? messages.filter(row => !removed.has(String(row.id))) : messages;
  const update = (entry: HistoryWindow): HistoryWindow => {
    const first = entry.messages[0]?.seq;
    const refreshFrom = first === undefined ? entry.refreshFrom : Math.min(entry.refreshFrom ?? Infinity, Number(first));
    const messages = scrub(entry.messages);
    // A short window that lost rows is filled from the latest page: its old epoch asks for one.
    const short = messages.length < entry.messages.length && messages.length < 40 && !entry.olderEnd;
    return { ...entry, messages, refreshFrom, unverified: true, sync: short ? entry.sync : { ...entry.sync, privacyEpoch: next.privacyEpoch } };
  };
  return { scrub, update, removed: [...removed] };
}
