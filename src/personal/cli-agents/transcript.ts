// Pure helpers for the conversation view: merging item pages and pushes by id,
// and grouping the flat item list into what the view renders.
import { isCliCommandRecord, modelFailureReason, normalizeCliTaskItem, unwrapPastedContent, type CliItem } from "../../../shared/cli-agents";
import { privateCliImageLinks } from "../../../shared/cli-images";

type ToolItem = Extract<CliItem, { kind: "tool" }>;
type ThinkingItem = Extract<CliItem, { kind: "thinking" }>;
export type ActivityItem = ToolItem | ThinkingItem;

function sameStringList(a?: readonly string[], b?: readonly string[]): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

/** Fast structural check so unchanged items keep their object identity across resets and polls. */
export function sameCliItem(a: CliItem, b: CliItem): boolean {
  if (a === b) return true;
  if (a.kind !== b.kind || a.id !== b.id || a.ts !== b.ts || a.seq !== b.seq) return false;
  switch (a.kind) {
    case "user":
      return b.kind === "user" && a.text === b.text && a.queued === b.queued && a.queuedByUser === b.queuedByUser && sameStringList(a.images, b.images);
    case "assistant":
      return b.kind === "assistant" && a.text === b.text && a.replyPhase === b.replyPhase;
    case "thinking":
      return b.kind === "thinking" && a.text === b.text;
    case "tool":
      return b.kind === "tool" && a.name === b.name && a.input === b.input && a.status === b.status && a.output === b.output;
    case "notice":
      return b.kind === "notice" && a.level === b.level && a.text === b.text && a.taskEnd?.id === b.taskEnd?.id && a.taskEnd?.state === b.taskEnd?.state;
    case "turn":
      return b.kind === "turn" && a.phase === b.phase;
  }
}

/** Adds pushed items. An id already shown is replaced in place (a tool call
 * gains its output and status); a new id goes after the last item that is not
 * newer than it. `reset` swaps the whole list for the pushed one. */
export function mergeItems(existing: readonly CliItem[], incoming: readonly CliItem[], reset = false, appendInRecordOrder = false): CliItem[] {
  if (reset) {
    const page = dedupe(incoming);
    if (page.length === existing.length && page.every((item, i) => sameCliItem(existing[i]!, item))) {
      return existing as CliItem[];
    }
    return page;
  }
  if (!incoming.length) return existing as CliItem[];
  let out: CliItem[] | null = null;
  const index = new Map(existing.map((item, at) => [item.id, at]));
  for (const item of incoming) {
    const target = out ?? existing;
    const at = index.get(item.id);
    if (at !== undefined) {
      if (sameCliItem(target[at]!, item)) continue;
      if (!out) out = [...existing];
      out[at] = item;
      continue;
    }
    if (!out) out = [...existing];
    let position = out.length;
    while (!appendInRecordOrder && position > 0 && out[position - 1].ts > item.ts) position--;
    if (position === out.length) {
      out.push(item);
      index.set(item.id, position);
      continue;
    }
    out.splice(position, 0, item);
    // positions after the insert point moved
    index.clear();
    out.forEach((entry, i) => index.set(entry.id, i));
  }
  return out ?? (existing as CliItem[]);
}

const STALE_RESET_TOLERANCE_MS = 5_000;

/** Applies a reset page (the newest page sent again). When the page starts at an item already shown,
 * everything before that item stays, so earlier pages the reader loaded survive; the page replaces the
 * rest. A page that shares nothing with what is shown replaces it all. `kept` says whether older
 * items were kept, in which case the page's own `more` no longer describes the list. */
export function resetItems(existing: readonly CliItem[], incoming: readonly CliItem[]): { items: CliItem[]; kept: boolean } {
  const existingById = new Map(existing.map((item) => [item.id, item]));
  const page = dedupe(incoming).map((item) => {
    const prev = existingById.get(item.id);
    return prev && sameCliItem(prev, item) ? prev : item;
  });
  const at = page.length ? existing.findIndex((item) => item.id === page[0].id) : -1;
  if (at <= 0) {
    if (page.length === existing.length && page.every((item, i) => item === existing[i])) {
      return { items: existing as CliItem[], kept: false };
    }
    return { items: page, kept: false };
  }
  const fresh = new Set(page.map((item) => item.id));
  const tailAfter = existing.slice(at).filter((item) => !fresh.has(item.id));
  let maxPageTs = 0;
  for (const item of page) if (item.ts > maxPageTs) maxPageTs = item.ts;
  // Guard against a stale mid-history reset page silently slicing off newer user turns already shown.
  if (maxPageTs > 0 && tailAfter.some((item) => item.kind === "user" && item.ts > maxPageTs + STALE_RESET_TOLERANCE_MS)) {
    const pageById = new Map(page.map((item) => [item.id, item]));
    const updated = existing.map((item) => pageById.get(item.id) ?? item);
    if (updated.every((item, i) => item === existing[i])) {
      return { items: existing as CliItem[], kept: true };
    }
    return { items: updated, kept: true };
  }
  const merged = [...existing.slice(0, at).filter((item) => !fresh.has(item.id)), ...page];
  if (merged.length === existing.length && merged.every((item, i) => item === existing[i])) {
    return { items: existing as CliItem[], kept: true };
  }
  return { items: merged, kept: true };
}

/** Canonical transcript state governed by `(epoch, seq)`. */
export interface TranscriptSyncState {
  epoch: number;
  items: CliItem[];
  more: boolean;
}

export interface TranscriptDelta {
  items: readonly CliItem[];
  removeIds?: readonly string[];
  epoch?: number;
  more?: boolean;
}

export interface TranscriptSnapshot {
  items: readonly CliItem[];
  more: boolean;
  epoch?: number;
}

function seqBounds(items: readonly CliItem[]): { min: number; max: number } | null {
  let min = Number.POSITIVE_INFINITY;
  let max = 0;
  for (const item of items) {
    if (item.seq !== undefined && item.seq > 0) {
      if (item.seq < min) min = item.seq;
      if (item.seq > max) max = item.seq;
    }
  }
  return max > 0 ? { min, max } : null;
}

/** Applies an incremental `(epoch, seq, removeIds)` update atomically.
 * Stale epochs are dropped; `removeIds` are deleted before `items` are upserted;
 * items with positive `seq` are positioned strictly by `seq` (never wall-clock `ts`). */
export function applyTranscriptDelta(state: TranscriptSyncState, delta: TranscriptDelta): TranscriptSyncState {
  if (delta.epoch !== undefined && state.epoch > 0 && delta.epoch < state.epoch) return state;
  const nextEpoch = delta.epoch !== undefined ? Math.max(state.epoch, delta.epoch) : state.epoch;
  const nextMore = delta.more !== undefined ? delta.more : state.more;

  const removed = delta.removeIds?.length ? new Set(delta.removeIds) : null;
  let out: CliItem[] | null = null;
  if (removed) {
    const filtered = state.items.filter((item) => !removed.has(item.id));
    if (filtered.length !== state.items.length) out = filtered;
  }

  if (delta.items.length) {
    const base = out ?? state.items;
    const index = new Map(base.map((item, at) => [item.id, at]));
    for (const item of delta.items) {
      const target = out ?? state.items;
      const at = index.get(item.id);
      if (at !== undefined) {
        const existing = target[at]!;
        if (sameCliItem(existing, item)) continue;
        if (!out) out = [...state.items];
        const prevSeq = existing.seq ?? 0;
        const nextSeq = item.seq ?? 0;
        if (prevSeq > 0 && nextSeq > 0 && prevSeq !== nextSeq) {
          out.splice(at, 1);
          let pos = out.length;
          while (pos > 0 && (out[pos - 1]!.seq ?? 0) > nextSeq) pos--;
          out.splice(pos, 0, item);
          index.clear();
          out.forEach((entry, i) => index.set(entry.id, i));
        } else {
          out[at] = item;
        }
        continue;
      }
      if (!out) out = [...state.items];
      const itemSeq = item.seq ?? 0;
      let position = out.length;
      if (itemSeq > 0) {
        while (position > 0 && (out[position - 1]!.seq ?? 0) > itemSeq) position--;
      }
      if (position === out.length) {
        out.push(item);
        index.set(item.id, position);
      } else {
        out.splice(position, 0, item);
        index.clear();
        out.forEach((entry, i) => index.set(entry.id, i));
      }
    }
  }

  if (!out && nextEpoch === state.epoch && nextMore === state.more) return state;
  return { epoch: nextEpoch, items: out ?? state.items, more: nextMore };
}

/** Applies an authoritative newest-page snapshot (HTTP `fetchItems`, WS `snapshot`, or WS `reset`).
 * - Stale `epoch` (< `state.epoch`): dropped.
 * - Strictly newer `epoch` (> `state.epoch` when `state.epoch > 0`): genuine rewind/truncation, clean replace.
 * - Same `epoch` with positive `seq`: interval reconciliation:
 *   - Strictly older (`maxP < minE`): stale snapshot, ignored.
 *   - Disjoint newer (`maxE < minP`): clean replace (avoids silent middle gaps).
 *   - Overlapping (`minE <= maxP && minP <= maxE`): keeps older loaded pages `< minP`,
 *     replaces `[minP, maxP]` with the snapshot, and preserves newer live items `> maxP`.
 * - Legacy unsequenced payloads fall back to `resetItems`. */
export function applyTranscriptSnapshot(state: TranscriptSyncState, snapshot: TranscriptSnapshot): TranscriptSyncState {
  if (snapshot.epoch !== undefined && state.epoch > 0 && snapshot.epoch < state.epoch) return state;
  const nextEpoch = snapshot.epoch !== undefined ? Math.max(state.epoch, snapshot.epoch) : state.epoch;
  const existingById = new Map(state.items.map((item) => [item.id, item]));
  const page = dedupe(snapshot.items).map((item) => {
    const prev = existingById.get(item.id);
    return prev && sameCliItem(prev, item) ? prev : item;
  });

  if (snapshot.epoch !== undefined && state.epoch > 0 && snapshot.epoch > state.epoch) {
    return { epoch: snapshot.epoch, items: page, more: snapshot.more };
  }

  if (!page.length) {
    if (state.items.length) {
      return nextEpoch === state.epoch ? state : { ...state, epoch: nextEpoch };
    }
    if (nextEpoch === state.epoch && snapshot.more === state.more) return state;
    return { epoch: nextEpoch, items: state.items, more: snapshot.more };
  }

  const pageBounds = seqBounds(page);
  const existingBounds = seqBounds(state.items);
  if (pageBounds) {
    if (!existingBounds) {
      const sameList = page.length === state.items.length && page.every((item, i) => item === state.items[i]);
      if (sameList && nextEpoch === state.epoch && snapshot.more === state.more) return state;
      return { epoch: nextEpoch, items: sameList ? state.items : page, more: snapshot.more };
    }
    if (pageBounds.max < existingBounds.min) {
      return nextEpoch === state.epoch ? state : { ...state, epoch: nextEpoch };
    }
    if (existingBounds.max < pageBounds.min) {
      return { epoch: nextEpoch, items: page, more: snapshot.more };
    }
    const freshIds = new Set(page.map((item) => item.id));
    const before = state.items.filter((item) => (item.seq ?? 0) > 0 && (item.seq ?? 0) < pageBounds.min && !freshIds.has(item.id));
    const after = state.items.filter((item) => (item.seq ?? 0) > pageBounds.max && !freshIds.has(item.id));
    const merged = [...before, ...page, ...after];
    const nextMore = before.length > 0 ? state.more : snapshot.more;
    const sameList = merged.length === state.items.length && merged.every((item, i) => item === state.items[i]);
    if (sameList && nextEpoch === state.epoch && nextMore === state.more) return state;
    return { epoch: nextEpoch, items: sameList ? state.items : merged, more: nextMore };
  }

  const next = resetItems(state.items, page);
  const nextMore = next.kept ? state.more : snapshot.more;
  if (next.items === state.items && nextEpoch === state.epoch && nextMore === state.more) return state;
  return { epoch: nextEpoch, items: next.items, more: nextMore };
}

/** User messages in the list, to tell whether earlier turns are in view. */
export function userTurns(items: readonly CliItem[]): number {
  return items.reduce((count, item) => count + (normalizeCliTaskItem(item).kind === "user" ? 1 : 0), 0);
}

/** Puts an older page in front. Items already shown win over the page's copy. */
export function prependItems(existing: readonly CliItem[], older: readonly CliItem[]): CliItem[] {
  const shown = new Set(existing.map((item) => item.id));
  return [...dedupe(older).filter((item) => !shown.has(item.id)), ...existing];
}

function dedupe(items: readonly CliItem[]): CliItem[] {
  const seen = new Set<string>();
  const out: CliItem[] = [];
  for (const item of items) {
    if (seen.has(item.id)) continue;
    seen.add(item.id);
    out.push(item);
  }
  return out;
}

/** Captured synchronously on the guide click. The tail can still grow in place
 * under the same native ID after the user speaks. */
export interface GuideMessage {
  id: string;
  text: string;
  at: number;
  uncertain?: boolean;
  known: ReadonlySet<string>;
  after?: string;
  tail?: Extract<CliItem, {kind: "assistant"}>;
}

export function guideTimeline(items: readonly CliItem[], guides: readonly GuideMessage[]): CliItem[] {
  if (!guides.length) return [...items];
  const echoes = new Set<string>();
  const rows: Array<{item: CliItem; rank: number}> = [];
  guides.forEach((guide, i) => {
    const boundary = guide.after ? items.findIndex(item => item.id === guide.after) : -1;
    const echo = items.find((item, index) => index > boundary && item.kind === "user" && item.text === guide.text &&
      !guide.known.has(item.id) && !echoes.has(item.id));
    if (echo) echoes.add(echo.id);
    rows.push({ item: { ...echo, kind: "user", id: echo?.id ?? "guide:" + guide.id, ts: guide.at, text: guide.text, queued: false }, rank: 2*i+1 });
  });
  for (const item of items) {
    if (echoes.has(item.id)) continue;
    const seen = guides.findIndex(guide => guide.known.has(item.id));
    let rank = 2 * (seen < 0 ? guides.length : seen);
    if (item.kind !== "assistant") { rows.push({ item, rank }); continue; }
    let offset = 0;
    let startAt = -Infinity;
    let id = item.id, ts = item.ts;
    for (const [i, guide] of guides.entries()) {
      const tail = guide.tail;
      if (tail?.id !== item.id || tail.text.length < offset || !item.text.startsWith(tail.text)) continue;
      if (tail.text.length > offset) {
        rows.push({ item: { ...item, id, ts: Math.min(guide.at, Math.max(startAt, tail.ts)), text: item.text.slice(offset, tail.text.length) }, rank });
      }
      offset = tail.text.length;
      id = "after-guide:" + guide.id;
      startAt = guide.at;
      ts = Math.max(item.ts, guide.at);
      rank = 2*i+2;
    }
    if (offset < item.text.length) rows.push({ item: { ...item, id, ts, text: item.text.slice(offset) }, rank });
  }
  // Keep the history that was already on screen in CLI record order. Only
  // the timeline from the first guide onward needs timestamp ordering.
  const first = guides[0];
  const before: CliItem[] = [];
  const after: typeof rows = [];
  for (const row of rows) {
    if (row.item.ts < first.at || first.known.has(row.item.id)) before.push(row.item);
    else after.push(row);
  }
  return before.concat(after.sort((a, b) => a.item.ts - b.item.ts || a.rank - b.rank).map(row => row.item));
}

export type Block =
  | { kind: "user"; id: string; item: Extract<CliItem, { kind: "user" }> }
  | { kind: "assistant"; id: string; item: Extract<CliItem, { kind: "assistant" }> }
  | { kind: "activity"; id: string; items: ActivityItem[] }
  | { kind: "notice"; id: string; level: "info" | "error"; text: string; /** a model call that failed for good */ failure?: boolean };

/** One block per user or assistant message, one per notice, and one block for
 * each run of adjacent tool calls and thinking. Turn markers only matter when
 * the turn was interrupted. */
export function groupItems(items: readonly CliItem[]): Block[] {
  const blocks: Block[] = [];
  for (const raw of items) {
    const item = normalizeCliTaskItem(raw);
    switch (item.kind) {
      case "user":
        // a `/model` switch and other commands leave bookkeeping records, not the user's words
        if (isCliCommandRecord(item.text)) break;
        blocks.push({ kind: "user", id: item.id, item });
        break;
      case "assistant":
        blocks.push({ kind: "assistant", id: item.id, item });
        break;
      case "tool":
      case "thinking": {
        const last = blocks[blocks.length - 1];
        if (last?.kind === "activity") last.items.push(item);
        else blocks.push({ kind: "activity", id: item.id, items: [item] });
        break;
      }
      case "notice": {
        if (!item.text) break;
        const previous = blocks.at(-1);
        if (item.level === "info" && item.text === "上下文已压缩" && previous?.kind === "notice" &&
            previous.level === item.level && previous.text === item.text) break;
        const reason = item.level === "error" ? modelFailureReason(item.text) : null;
        blocks.push(reason
          ? { kind: "notice", id: item.id, level: "error", text: "模型调用失败：" + reason, failure: true }
          : { kind: "notice", id: item.id, level: item.level, text: item.text });
        break;
      }
      case "turn":
        if (item.phase === "aborted") blocks.push({ kind: "notice", id: item.id, level: "info", text: "已中断" });
        break;
    }
  }
  return blocks;
}

export type TranscriptRow = Block | { kind: "progress"; id: string; blocks: Block[]; durationMs?: number; expanded?: boolean };

function blockTsBounds(blocks: readonly Block[]): { first: number; last: number } {
  let first = 0, last = 0;
  const record = (ts: number) => {
    if (ts <= 0) return;
    if (first === 0 || ts < first) first = ts;
    if (ts > last) last = ts;
  };
  for (const block of blocks) {
    if (block.kind === "user" || block.kind === "assistant") record(block.item.ts);
    else if (block.kind === "activity") for (const item of block.items) record(item.ts);
  }
  return { first, last };
}

/** A recorded turn can contain steering messages. For older logs without turn
 * markers, the next user prompt or the session becoming idle closes the turn. */
export function transcriptRows(items: readonly CliItem[], active: boolean): TranscriptRow[] {
  const rows: TranscriptRow[] = [];
  let pending: CliItem[] = [];
  let marked = false;
  let turnStart = 0;
  function flush(closed: boolean, aborted = false, turnEnd = 0) {
    const blocks = groupItems(pending);
    const openedAt = turnStart;
    pending = [];
    turnStart = 0;
    if (!closed) { rows.push(...blocks); return; }
    const last = blocks.at(-1);
    const interrupted = aborted || (last?.kind === "notice" && last.level === "error");
    const explicit = blocks.some(block => block.kind === "assistant" && block.item.replyPhase === "final");
    const tail = [...blocks].reverse().find(block => block.kind === "activity" || (block.kind === "assistant" && block.item.replyPhase !== "artifact"));
    let userCount = 0;
    let hasGuide = false;
    for (const block of blocks) {
      if (block.kind === "user") {
        userCount++;
        if (block.id.startsWith("guide:") || userCount > 1) hasGuide = true;
      } else if (block.kind === "assistant" && block.id.startsWith("after-guide:")) {
        hasGuide = true;
      }
    }
    let progress: Block[] = [];
    let anchorTs = openedAt > 0 ? openedAt : 0;
    function emitProgress(next?: Block) {
      if (!progress.length) return;
      const bounds = blockTsBounds(progress);
      const endTs = next?.kind === "assistant" && next.item.ts > 0 ? next.item.ts : (turnEnd > 0 ? turnEnd : bounds.last);
      const startTs = anchorTs > 0 && anchorTs <= endTs ? anchorTs : bounds.first;
      const durationMs = startTs > 0 && endTs > startTs ? endTs - startTs : undefined;
      rows.push({ kind: "progress", id: "progress:" + progress[progress.length - 1].id, blocks: progress, ...(durationMs ? { durationMs } : {}), ...(hasGuide ? { expanded: true } : {}) });
      progress = [];
    }
    for (const block of blocks) {
      if (block.kind === "activity" || (block.kind === "assistant" && block.item.replyPhase !== "artifact" &&
          block.item.replyPhase !== "final" && (interrupted || explicit || block !== tail || block.item.replyPhase === "commentary"))) {
        progress.push(block);
      } else {
        emitProgress(block);
        rows.push(block);
        if ((block.kind === "user" || block.kind === "assistant") && block.item.ts > 0) anchorTs = block.item.ts;
      }
    }
    emitProgress();
  }
  for (const item of items) {
    if (item.kind === "turn") {
      flush(true, item.phase === "aborted", item.phase === "started" ? 0 : item.ts);
      marked = item.phase === "started";
      turnStart = item.phase === "started" && item.ts > 0 ? item.ts : 0;
      if (item.phase === "aborted") rows.push({ kind: "notice", id: item.id, level: "info", text: "已中断" });
    } else {
      if (!marked && item.kind === "user" && !item.queued && !item.id.startsWith("guide:")) flush(true);
      pending.push(item);
    }
  }
  flush(!active);
  return rows.filter((row, index) => {
    const previous = rows[index - 1];
    return !(row.kind === "notice" && row.level === "info" && row.text === "上下文已压缩" &&
      previous?.kind === "notice" && previous.level === row.level && previous.text === row.text);
  });
}

/** First line of a tool's input, cut for a one-line summary. */
export function toolSummary(input: string, max = 120): string {
  const line = input.trim().split(/\r?\n/, 1)[0] ?? "";
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

/** What the activity disclosure needs: the step count, failures and whether
 * a tool is still running. Thinking counts as a step but never as running. */
export function activityStats(items: readonly ActivityItem[]) {
  const steps = items.map((item) => ({ tool_name: item.kind === "tool" ? item.name : "thinking", status: item.kind === "tool" && item.status === "error" ? "failed" : "ok" }));
  return { stepCount: items.length, steps, live: items.some((item) => item.kind === "tool" && item.status === "running") };
}

/** The id the next older page ends before, or undefined with nothing loaded. */
export function oldestId(items: readonly CliItem[]): string | undefined {
  return items[0]?.id;
}

/** The last assistant block of each reply: its conclusion. Only it carries copy and branch;
 * the text the agent wrote between its steps does not. */
export function replyTails(blocks: readonly Block[]): Set<string> {
  const tails = new Set<string>();
  let last: string | undefined;
  for (const block of blocks) {
    if (block.kind === "user") { if (last) tails.add(last); last = undefined; }
    else if (block.kind === "assistant") last = block.id;
  }
  if (last) tails.add(last);
  return tails;
}

/** A message sent from this page that the session's records do not hold yet. */
export interface PendingSend { id: string; text: string; at: number; known: ReadonlySet<string>; queueId?: string }

const plainPendingText = (text: string) => privateCliImageLinks(unwrapPastedContent(text)).replace(/\s+/g, " ").trim();

/** Index of the last item in `items` already present in `known`, or -1. */
export function lastKnownIndex(items: readonly CliItem[], known: ReadonlySet<string>): number {
  for (let i = items.length - 1; i >= 0; i--) {
    if (known.has(items[i].id)) return i;
  }
  return -1;
}

/** First index after `lastKnownIndex` holding a fresh (non-synthetic, non-stale) item, or -1. */
export function findPendingInsertIndex(
  items: readonly CliItem[],
  known: ReadonlySet<string>,
  sentAt?: number,
): number {
  const start = lastKnownIndex(items, known) + 1;
  const floor = sentAt !== undefined && sentAt > STALE_RESET_TOLERANCE_MS ? sentAt - STALE_RESET_TOLERANCE_MS : 0;
  for (let i = start; i < items.length; i++) {
    const item = items[i];
    if (item.id.startsWith("pending:") || known.has(item.id)) continue;
    if (floor > 0 && item.ts > 0 && item.ts < floor) continue;
    return i;
  }
  return -1;
}

export function isNewAgentItem(item: CliItem, known: ReadonlySet<string>): boolean {
  return item.kind !== "user" && item.kind !== "turn" && (item.kind !== "notice" || !!item.text) && !known.has(item.id);
}

/** Whether a new agent reply/activity appeared after the snapshot captured in `known`. */
export function hasNewAgentItem(items: readonly CliItem[], known: ReadonlySet<string>): boolean {
  const start = lastKnownIndex(items, known) + 1;
  for (let i = start; i < items.length; i++) {
    if (isNewAgentItem(items[i], known)) return true;
  }
  return false;
}

/** Drops each pending message once the records hold it: a user item that was not there at its
 * send with the same text, or (once the agent has answered after it) the earliest such item.
 * The same list when nothing settled. */
export function settlePending<T extends { text: string; known?: ReadonlySet<string> }>(list: readonly T[], items: readonly CliItem[]): T[] {
  if (!list.length) return list as T[];
  const claimed = new Set<string>();
  const next = list.filter((entry) => {
    if (!entry.known) return true;
    const known = entry.known;
    const tail = items.slice(lastKnownIndex(items, known) + 1);
    const fresh = tail.filter((item): item is Extract<CliItem, { kind: "user" }> => item.kind === "user" && !known.has(item.id) && !claimed.has(item.id));
    const text = plainPendingText(entry.text);
    const answered = tail.some((item) => isNewAgentItem(item, known));
    const hit = fresh.find((item) => plainPendingText(item.text) === text) ?? (answered ? fresh[0] : undefined);
    if (!hit) return true;
    claimed.add(hit.id);
    return false;
  });
  return next.length === list.length ? (list as T[]) : next;
}
