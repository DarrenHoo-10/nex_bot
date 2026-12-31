// Pending permission and question requests of Agent sessions (design section
// 8), kept as plain data: what Core sent, what this page did with it, and how a
// card reads at a given moment. No React, no network.
import type { CliAnswerDecision, CliRequestQuestion, CliRequestResolvedBy, CliRequestView, CliSessionKey } from "../../../shared/cli-agents";

export const MESSAGE_CONFIRM_TOOL = "nexbot:message:confirm";
export const MESSAGE_CONFIRM_TITLE = "发送会话消息";

/** Core closes a request at its own expiry; a card only reads "expired" a little after, so clock skew does not lock a live one. */
export const EXPIRY_GRACE_MS = 5000;
/** Closed cards kept per session, newest last. */
export const CLOSED_KEEP = 10;
/** How long a card stays above the box after it closed, so the answer is seen; then it leaves. */
export const CLOSED_SHOW_MS = 4000;
/** Keep a revealed secret card mounted for its 30s self-destruct countdown even after Core resolves the one-time ticket. */
const REVEAL_CLOSED_SHOW_MS = 35_000;
// A request that timed out stays as a lapsed card until it is retried or dismissed (§11): it never just vanishes.
const closedShowMs = (record: RequestRecord) => record.by === "timeout" ? Infinity
  : record.view.kind === "secret-reveal" ? REVEAL_CLOSED_SHOW_MS : CLOSED_SHOW_MS;

export interface RequestRecord {
  view: CliRequestView;
  closed: boolean;
  /** Optimistically closed locally while the background answer request is still settling. */
  optimistic?: boolean;
  /** True once Core confirmed resolution via WebSocket (`request.resolved`). */
  serverConfirmed?: boolean;
  /** Reopened after a background answer submission failed; render minimized instead of re-popping a modal. */
  reopenedAfterFailure?: boolean;
  /** A local not_found can be reversed by the next authoritative request list. */
  inferredGone?: boolean;
  /** what this page answered, when it was this page */
  decision?: CliAnswerDecision;
  /** Local HTTP receipt, independent of the request.resolved push. */
  outcome?: string;
  /** allowed for the rest of the session */
  always?: boolean;
  by?: CliRequestResolvedBy;
  /** when this page saw it close */
  closedAt?: number;
  /** hidden after the user retried, dismissed it, or sent a follow-up message */
  dismissed?: boolean;
}

export type RequestStore = ReadonlyMap<CliSessionKey, readonly RequestRecord[]>;

export const EMPTY_STORE: RequestStore = new Map();

function trim(records: RequestRecord[]): RequestRecord[] {
  const closed = records.filter((record) => record.closed);
  if (closed.length <= CLOSED_KEEP) return records;
  const drop = new Set(closed.slice(0, closed.length - CLOSED_KEEP));
  return records.filter((record) => !drop.has(record));
}

function put(store: RequestStore, key: CliSessionKey, records: RequestRecord[]): RequestStore {
  const next = new Map(store);
  if (records.length) next.set(key, trim(records));
  else next.delete(key);
  return next;
}

// A refusal reconciled after reconnect reissues the same ID with a newer creation time.
function reissued(record: RequestRecord, view: CliRequestView): boolean {
  return record.by === "nexbot" && Boolean(!record.decision || record.outcome === "unknown" || record.optimistic) &&
    view.tool === "request_user_input_async" && record.view.tool === view.tool &&
    record.view.id === view.id && record.view.key === view.key && view.createdAt > record.view.createdAt;
}

/** `requests` for one session is its whole pending list: it replaces the open
 * cards. A card that is no longer listed was closed without a word, so it goes.
 * A closed card requires an explicit reissue. */
export function setPending(store: RequestStore, key: CliSessionKey, views: readonly CliRequestView[]): RequestStore {
  const current = store.get(key) ?? [];
  const closed = current.filter(record => record.closed && !views.some(view =>
    reissued(record, view) || (record.inferredGone && view.key === key && view.id === record.view.id
      && view.createdAt >= record.view.createdAt)));
  const seen = new Set(closed.map((record) => record.view.id));
  const open = views.filter((view) => !seen.has(view.id) && view.key === key).map((view) => ({ view, closed: false }) as RequestRecord);
  const combined = [...closed, ...open];
  if (combined.length === 0 && !store.has(key)) return store;
  if (
    combined.length === current.length &&
    combined.every((record, i) => {
      const prev = current[i]!;
      return prev.closed === record.closed &&
        prev.view.id === record.view.id &&
        prev.view.createdAt === record.view.createdAt &&
        prev.view.expiresAt === record.view.expiresAt &&
        prev.view.tool === record.view.tool &&
        prev.view.detail === record.view.detail &&
        prev.view.summary === record.view.summary;
    })
  ) {
    return store;
  }
  return put(store, key, combined);
}

/** Adds the pending requests of an HTTP answer. Never removes: a push may
 * have arrived while the answer was on its way. */
export function mergePending(store: RequestStore, views: readonly CliRequestView[]): RequestStore {
  let next = store;
  for (const view of views) {
    const current = (next.get(view.key) ?? []).filter(record => !reissued(record, view));
    if (current.some((record) => record.view.id === view.id)) continue;
    next = put(next, view.key, [...current, { view, closed: false }]);
  }
  return next;
}

/** Replaces every session's open cards with an authoritative full HTTP pending snapshot while
 * preserving closed/answered cards and reissue tracking. Callers only invoke this when no newer
 * stream request event arrived while the HTTP snapshot was in flight. */
export function reconcilePending(store: RequestStore, views: readonly CliRequestView[]): RequestStore {
  const byKey = new Map<CliSessionKey, CliRequestView[]>();
  for (const view of views) {
    const list = byKey.get(view.key);
    if (list) list.push(view);
    else byKey.set(view.key, [view]);
  }
  const keys = new Set<CliSessionKey>([...store.keys(), ...byKey.keys()]);
  let next = store;
  for (const key of keys) {
    next = setPending(next, key, byKey.get(key) ?? []);
  }
  return next;
}

/** A fresh list subscription follows with the pending cards of every session
 * that has any, so what was open before is stale. */
export function dropOpen(store: RequestStore): RequestStore {
  let changed = false;
  const next = new Map<CliSessionKey, readonly RequestRecord[]>();
  for (const [key, records] of store) {
    const closed = records.filter((record) => record.closed);
    if (closed.length !== records.length) changed = true;
    if (closed.length) next.set(key, closed.length === records.length ? records : closed);
    else changed = true;
  }
  return changed ? next : store;
}

function close(
  store: RequestStore,
  key: CliSessionKey,
  id: string,
  patch: Pick<RequestRecord, "by" | "decision" | "always" | "outcome" | "inferredGone" | "optimistic" | "serverConfirmed">,
): RequestStore {
  const current = store.get(key);
  // The WebSocket close often arrives before the HTTP receipt, or an optimistic local close is being confirmed.
  const record = current?.find(entry => entry.view.id === id && (
    !entry.closed
    || entry.optimistic
    || (patch.outcome && entry.by === "nexbot" && !entry.decision)
  ));
  if (!current || !record) return store;
  const rest = current.filter((entry) => entry !== record);
  const nextRecord: RequestRecord = {
    ...record,
    closed: true,
    closedAt: record.closed && record.closedAt ? record.closedAt : Date.now(),
    ...patch,
    reopenedAfterFailure: undefined,
  };
  return put(store, key, [...rest, nextRecord]);
}

export function inferRequestGone(store: RequestStore, key: CliSessionKey, id: string): RequestStore {
  const record = store.get(key)?.find((entry) => entry.view.id === id);
  if (record?.serverConfirmed) return store;
  return close(store, key, id, { by: "gone", inferredGone: true, optimistic: false });
}

export function resolveRequest(store: RequestStore, key: CliSessionKey, id: string, by: CliRequestResolvedBy): RequestStore {
  const list = store.get(key);
  const record = list?.find((entry) => entry.view.id === id);
  if (record?.inferredGone) {
    return put(store, key, list!.map(row => row === record ? { ...row, by, inferredGone: false, optimistic: false, serverConfirmed: true } : row));
  }
  // An optimistic answer from this page already recorded what was chosen; just mark server confirmation.
  if (record?.closed) {
    if (record.optimistic || !record.serverConfirmed) {
      return put(store, key, list!.map(row => row === record ? { ...row, optimistic: false, serverConfirmed: true } : row));
    }
    return store;
  }
  return close(store, key, id, { by, optimistic: false, serverConfirmed: true });
}

export function markAnswered(
  store: RequestStore,
  key: CliSessionKey,
  id: string,
  decision: CliAnswerDecision,
  always?: boolean,
  outcome?: string,
  optimistic = false,
): RequestStore {
  return close(store, key, id, {
    by: "nexbot",
    decision,
    optimistic,
    ...(outcome ? { outcome } : {}),
    ...(always && decision === "allow" ? { always: true } : {}),
  });
}

/** Reopens an optimistically answered request when background submission definitively failed and Core did not resolve it. */
export function reopenRequest(store: RequestStore, key: CliSessionKey, id: string, createdAt?: number): RequestStore {
  const list = store.get(key);
  const record = list?.find((entry) => entry.view.id === id);
  if (!list || !record || !record.closed || record.serverConfirmed) return store;
  if (createdAt !== undefined && record.view.createdAt !== createdAt) return store;
  const rest = list.filter((entry) => entry !== record);
  return put(store, key, [...rest, { view: record.view, closed: false, reopenedAfterFailure: true }]);
}

/** Hides lapsed cards once the user retries, dismisses them, or sends another message.
 * An open (locally expired) card is also closed as timeout so late lists do not restore it. */
export function dismissRequests(store: RequestStore, key: CliSessionKey, ids: readonly string[]): RequestStore {
  const current = store.get(key);
  if (!current?.length || !ids.length) return store;
  const drop = new Set(ids);
  let changed = false;
  const kept: RequestRecord[] = [];
  const newlyClosed: RequestRecord[] = [];
  for (const record of current) {
    if (!drop.has(record.view.id) || record.dismissed) {
      kept.push(record);
      continue;
    }
    changed = true;
    if (record.closed) kept.push({ ...record, dismissed: true });
    else newlyClosed.push({ ...record, closed: true, by: "timeout", closedAt: Date.now(), dismissed: true });
  }
  return changed ? put(store, key, [...kept, ...newlyClosed]) : store;
}

export type CardState = "delivered" | "queued" | "unconfirmed" | "pending" | "allowed" | "always" | "denied" | "answered" | "terminal" | "gone" | "expired";

export function cardState(record: RequestRecord, now: number): CardState {
  if (!record.closed) return now > record.view.expiresAt + EXPIRY_GRACE_MS ? "expired" : "pending";
  switch (record.by) {
    case "terminal": return "terminal";
    case "gone": return "gone";
    case "timeout": return "expired";
    default:
      if (record.view.tool === "request_user_input_async" && record.decision === "allow") {
        if (record.optimistic && !record.outcome) return "answered";
        return record.outcome === "ok" ? "delivered" : record.outcome === "queued" ? "queued" : "unconfirmed";
      }
      if (record.decision === "deny") return "denied";
      if (record.decision === "allow") return record.view.kind === "question" ? "answered" : record.always ? "always" : "allowed";
      return "answered";
  }
}

export const CARD_STATE_TEXT: Record<CardState, string> = {
  pending: "等你处理",
  allowed: "已允许",
  always: "本会话已允许",
  denied: "已拒绝",
  answered: "已处理",
  delivered: "回答已送达",
  queued: "回答已入队，待送达",
  unconfirmed: "回答送达待确认",
  terminal: "已在终端处理",
  gone: "会话已结束",
  expired: "已过期",
};

/** The cards shown above the box: open ones, and closed ones for CLOSED_SHOW_MS after they closed. Open cards first. */
export function shownCards(records: readonly RequestRecord[], now: number): RequestRecord[] {
  // Only one modal is visible. An async question must not cover the approval blocking its answer.
  const rank = (record: RequestRecord) => record.closed ? 2 : record.view.tool === "request_user_input_async" ? 1 : 0;
  return records.filter((record) => !record.dismissed && (!record.closed || now < (record.closedAt ?? 0) + closedShowMs(record)))
    .sort((a, b) => rank(a) - rank(b));
}

export function pendingOf(store: RequestStore, key: CliSessionKey, now: number): RequestRecord[] {
  return (store.get(key) ?? []).filter((record) => cardState(record, now) === "pending");
}

/** Pending requests per session, for the list's badges. */
export function pendingCounts(store: RequestStore, now: number): Map<CliSessionKey, number> {
  const counts = new Map<CliSessionKey, number>();
  for (const [key, records] of store) {
    const count = records.filter((record) => cardState(record, now) === "pending").length;
    if (count) counts.set(key, count);
  }
  return counts;
}

export function pendingViews(store: RequestStore, now: number): CliRequestView[] {
  const views: CliRequestView[] = [];
  for (const records of store.values()) for (const record of records) if (cardState(record, now) === "pending") views.push(record.view);
  return views;
}

/** The next time a card changes after `now` (an open card flips to expired, a closed one leaves), or null when none will. */
export function nextExpiry(store: RequestStore, now: number): number | null {
  let next: number | null = null;
  for (const records of store.values()) {
    for (const record of records) {
      if (record.dismissed) continue;
      const at = record.closed ? (record.closedAt ?? 0) + closedShowMs(record) + 1 : record.view.expiresAt + EXPIRY_GRACE_MS + 1;
      if (at <= now || !Number.isFinite(at)) continue;
      if (next === null || at < next) next = at;
    }
  }
  return next;
}

// ---------------------------------------------------------------------------
// Questions

/** Sentinel stored in Selection when the user picks the inline "其他" custom input. */
export const OTHER_CHOICE = "__other__";

/** Chosen labels per question index. */
export type Selection = Readonly<Record<number, readonly string[]>>;
/** Custom free-text answers per question index for the "其他" choice. */
export type OtherAnswers = Readonly<Record<number, string>>;

export function toggleChoice(selection: Selection, index: number, label: string, multi: boolean): Selection {
  const chosen = selection[index] ?? [];
  if (!multi) return { ...selection, [index]: [label] };
  return { ...selection, [index]: chosen.includes(label) ? chosen.filter((entry) => entry !== label) : [...chosen, label] };
}

export function questionAnswered(
  question: CliRequestQuestion,
  index: number,
  selection: Selection,
  other: OtherAnswers = {},
): boolean {
  const otherText = (other[index] ?? "").trim();
  if (!question.options.length) return otherText.length > 0;
  const chosen = selection[index] ?? [];
  if (!chosen.length) return false;
  const hasPreset = chosen.some((entry) => entry !== OTHER_CHOICE);
  const hasOther = chosen.includes(OTHER_CHOICE);
  if (hasOther && !otherText) return hasPreset;
  return hasPreset || (hasOther && otherText.length > 0);
}

export function answersComplete(
  questions: readonly CliRequestQuestion[] | undefined,
  selection: Selection,
  other: OtherAnswers = {},
): boolean {
  if (!questions?.length) return false;
  return questions.every((question, index) => question.optional === true || questionAnswered(question, index, selection, other));
}

/** The `answers` Core takes: the question text to the chosen label, several labels joined by ", ". */
export function answersFor(
  questions: readonly CliRequestQuestion[],
  selection: Selection,
  other: OtherAnswers = {},
): Record<string, string> {
  const out: Record<string, string> = {};
  questions.forEach((question, index) => {
    if (!question.options.length) {
      const custom = (other[index] ?? "").trim();
      if (custom || !question.optional) out[question.question] = custom;
      return;
    }
    const chosen = selection[index] ?? [];
    const labels = question.options.map((option) => option.label).filter((label) => chosen.includes(label));
    if (chosen.includes(OTHER_CHOICE)) {
      const custom = (other[index] ?? "").trim();
      if (custom) labels.push(custom);
    }
    const joined = labels.join(", ");
    if (joined || !question.optional) out[question.question] = joined;
  });
  return out;
}
