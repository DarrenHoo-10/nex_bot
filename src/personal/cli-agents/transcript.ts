// Pure helpers for the conversation view: merging item pages and pushes by id,
// and grouping the flat item list into what the view renders.
import { CLI_COMPACT_TEXT, isCliCommandRecord, isCliCompactNotice, isInterruptRecord, modelFailureReason, normalizeCliTaskItem, stripLeadingMemoryContext, unwrapPastedContent, type CliEngine, type CliItem, type CliPasteRange, type CliTurnInfo } from "../../../shared/cli-agents";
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
  if (a.kind !== b.kind || a.id !== b.id || a.ts !== b.ts || a.seq !== b.seq || a.turnId !== b.turnId) return false;
  const left = a.turnInfo, right = b.turnInfo;
  if (left !== right && (!left || !right || left.revision !== right.revision || left.state !== right.state ||
    left.startedAt !== right.startedAt || left.endedAt !== right.endedAt || left.nativeComplete !== right.nativeComplete ||
    left.hasDetails !== right.hasDetails ||
    left.preview !== right.preview || left.activity !== right.activity || left.provisionalId !== right.provisionalId ||
    !sameStringList(left.pages, right.pages) || !sameStringList(left.files, right.files))) return false;
  switch (a.kind) {
    case "user":
      return b.kind === "user" && a.text === b.text && a.queued === b.queued && a.queuedByUser === b.queuedByUser && sameStringList(a.images, b.images) &&
        (a.pasteRanges === b.pasteRanges || (a.pasteRanges?.length === b.pasteRanges?.length && !!a.pasteRanges?.every((range, i) =>
          range.start === b.pasteRanges?.[i]?.start && range.length === b.pasteRanges?.[i]?.length)));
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
  view?: "conversation";
}

export interface TranscriptDelta {
  items: readonly CliItem[];
  removeIds?: readonly string[];
  epoch?: number;
  more?: boolean;
  view?: "conversation";
}

export interface TranscriptSnapshot {
  items: readonly CliItem[];
  more: boolean;
  epoch?: number;
  view?: "conversation";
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
  const previousView = state.view ?? (state.items[0]?.turnId ? "conversation" : undefined);
  const view = delta.view ?? (delta.items[0]?.turnId ? "conversation" : previousView);
  if (view === "conversation" && (previousView !== view || (state.epoch > 0 && nextEpoch > state.epoch))) {
    state = { view, items: [], epoch: nextEpoch, more: false };
  }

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
  return { epoch: nextEpoch, items: out ?? state.items, more: nextMore, ...(view ? { view } : {}) };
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

  // Projected pages are authoritative for whole turns. An activity can remove
  // the trailing provisional reply or replace the first visible item itself;
  // reconciling just the visible seq interval would resurrect those records.
  const projected = snapshot.view === "conversation" || !!page[0]?.turnId;
  if (projected) {
    const sameFeed = (state.view === "conversation" || !!state.items[0]?.turnId)
      && (state.epoch === 0 || nextEpoch === state.epoch);
    if (sameFeed && !page.length && state.items.length) {
      return nextEpoch === state.epoch ? state : { ...state, epoch: nextEpoch };
    }
    const first = sameFeed && page.length ? state.items.findIndex(item => item.turnId === page[0]!.turnId) : -1;
    const merged = first > 0 ? [...state.items.slice(0, first), ...page] : page;
    if (sameFeed && page.length) {
      const bounds = seqBounds(page);
      if (bounds) {
        const covered = new Set(page.map(item => item.turnId));
        // A delayed same-epoch refresh must not hide a newer live turn. A
        // shorter reset for the *same* turn must still retract tentative text.
        const after = state.items.filter(item => (item.seq ?? 0) > bounds.max && !covered.has(item.turnId));
        if (after.length && after.length === state.items.length) return state;
        merged.push(...after);
      }
    }
    const more = first > 0 ? state.more : snapshot.more;
    if (sameFeed && state.more === more && merged.length === state.items.length && merged.every((item, i) => item === state.items[i])) return state;
    return { epoch: nextEpoch, items: merged, more, view: "conversation" };
  }
  if (state.view === "conversation") {
    if (!page.length && state.items.length && !(snapshot.epoch !== undefined && state.epoch > 0 && snapshot.epoch > state.epoch)) {
      return nextEpoch === state.epoch ? state : { ...state, epoch: nextEpoch };
    }
    return { epoch: nextEpoch, items: page, more: snapshot.more };
  }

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

/** Count prompts, excluding CLI bookkeeping and the interruption notice. */
export function userTurns(items: readonly CliItem[], hidden?: ReadonlySet<string>): number {
  let turns = 0;
  for (const item of items) {
    if (item.kind !== "user" || hidden?.has(item.id) || normalizeCliTaskItem(item).kind !== "user") continue;
    if (!isCliCommandRecord(item.text) && !isInterruptRecord(item.text)) turns++;
  }
  return turns;
}

/** Six pages normally cover three turns. Only spend the extended budget while
 * the entire loaded tail lacks a prompt. Even promptless logs stay bounded. */
export function shouldLoadEarlierTurns(items: readonly CliItem[], pages: number, hidden?: ReadonlySet<string>): boolean {
  if (!items.length || items[0]?.turnId || pages >= 24) return false;
  const turns = userTurns(items, hidden);
  return turns === 0 || (turns < 3 && pages < 6);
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
  pasteRanges?: CliPasteRange[];
  id: string;
  text: string;
  at: number;
  accepted?: boolean;
  known: ReadonlySet<string>;
  tail?: Extract<CliItem, {kind: "assistant"}>;
  /** Latest visible version of the same stream. The split point stays at tail. */
  continued?: Extract<CliItem, {kind: "assistant"}>;
}

export function trackGuideStream(guides: GuideMessage[], items: readonly CliItem[]): GuideMessage[] {
  const guide = guides.at(-1);
  if (!guide?.tail) return guides;
  const last = guide.continued ?? guide.tail;
  const reply = items.find(item => item.id === last.id);
  if (reply?.kind !== "assistant" || reply.replyPhase || last.text.startsWith(reply.text)) return guides;
  return [...guides.slice(0, -1), { ...guide, continued: reply }];
}

/** Capture only what the conversation showed, never an older answer or a raw log entry. */
export function guideTail(items: readonly CliItem[], guideId: string, at: number, guides: readonly GuideMessage[]): GuideMessage["tail"] {
  const turn = conversationTurns(items, true).at(-1);
  if (!turn || turn.info.state !== "running") return;
  for (let i = turn.blocks.length - 1; i >= 0; i--) {
    const block = turn.blocks[i];
    if (block.kind === "user") break;
    if (block.kind === "assistant" && block.item.replyPhase !== "artifact") return block.item.replyPhase ? undefined : block.item;
  }
  const text = guidePreview(turn, guides);
  if (turn.legacyDetails || !text) return;
  return { kind: "assistant", id: "guide-preview:" + guideId, turnId: turn.id, ts: at, text };
}

export function guidePreview(turn?: ConversationTurn, guides?: readonly GuideMessage[]) {
  if (!turn || turn.info.provisionalId) return;
  const text = turn.info.preview?.trim();
  if (!text || guides?.some(g => g.tail?.turnId === turn.id && (g.continued ?? g.tail).text.trim().startsWith(text))) return;
  return text;
}

export function isGuideSnapshot(item: CliItem) {
  return "guideSnapshot" in item && item.guideSnapshot === true;
}

export function guideTimeline(items: readonly CliItem[], guides: readonly GuideMessage[]): CliItem[] {
  if (!guides.length) return [...items];
  // A later operation can move the entire provisional reply into execution details.
  // Feed the last captured prefix through the same splitter as a still-growing reply.
  // A page loaded later can predate every captured ID, including an identical prompt.
  const firstUser = items.findIndex(item => item.kind === "user" && guides[0].known.has(item.id));
  const history = new Set(items.slice(0, Math.max(0, firstUser)).map(item => item.id));
  const sources = [...items];
  for (const guide of [...guides].reverse()) {
    const tail = guide.continued ?? guide.tail;
    if (!tail || sources.some(item => item.id === tail.id)) continue;
    if (tail.turnId && !items.some(item => item.turnId === tail.turnId)) continue;
    // When the device promotes a progress preview to a recorded segment it
    // gains a native ID. Keep the existing split point without rendering it twice.
    if (tail.turnId) {
      const at = sources.findIndex(item => item.turnId === tail.turnId && item.kind === "assistant" &&
        item.replyPhase !== "artifact" && item.text.trim() === tail.text.trim() && !guide.known.has(item.id));
      if (at >= 0) {
        if (sources[at].kind === "assistant" && !sources[at].replyPhase) sources[at] = { ...sources[at], id: tail.id };
        continue;
      }
    }
    let index = sources.length;
    while (index > 0 && !guide.known.has(sources[index - 1].id)) index--;
    sources.splice(index, 0, { ...tail, turnInfo: undefined });
  }
  const echoes = new Set<string>();
  const rows: Array<{item: CliItem; rank: number}> = [];
  guides.forEach((guide, i) => {
    const text = plainPendingText(guide.text);
    const echo = items.find(item => item.kind === "user" && !history.has(item.id) && !guide.known.has(item.id) && !echoes.has(item.id) &&
      !item.id.startsWith("pending:") && plainPendingText(item.text) === text);
    if (echo) echoes.add(echo.id);
    rows.push({ item: { ...echo, kind: "user", id: echo?.id ?? "guide:" + guide.id, ts: guide.at, text: guide.text, pasteRanges: guide.pasteRanges, queued: false }, rank: 2*i+1 });
  });
  for (const item of sources) {
    if (echoes.has(item.id)) continue;
    const seen = history.has(item.id) ? 0 : guides.findIndex(guide => guide.known.has(item.id) || guide.tail?.id === item.id);
    let rank = 2 * (seen < 0 ? guides.length : seen);
    if (item.kind !== "assistant") { rows.push({ item, rank }); continue; }
    // Some engines append to the same record, others replace its contents.
    // In both cases the text visible at the click stays above the guide.
    let prefix = "";
    let startAt = -Infinity;
    let id = item.id;
    for (const [i, guide] of guides.entries()) {
      const tail = guide.tail;
      if (tail?.id !== item.id) continue;
      const text = tail.text.startsWith(prefix) ? tail.text.slice(prefix.length) : tail.text;
      if (text) {
        const part = { ...tail, id, turnInfo: id === item.id ? item.turnInfo : undefined,
          ts: Math.min(guide.at, Math.max(startAt, tail.ts)), text, guideSnapshot: true };
        rows.push({ item: part, rank });
      }
      prefix = tail.text;
      id = "after-guide:" + guide.id;
      startAt = guide.at;
      rank = 2*i+2;
    }
    if (!prefix) rows.push({ item, rank });
    else if (!prefix.startsWith(item.text)) {
      const text = item.text.startsWith(prefix) ? item.text.slice(prefix.length) : item.text;
      const part = { ...item, id, ts: Math.max(item.ts, startAt), text, guideSnapshot: !item.replyPhase };
      rows.push({ item: part, rank });
    }
  }
  // The CLI and this client may have different clocks. Each click separates
  // what was on screen from later output. Keep record order within each segment.
  return rows.sort((a, b) => a.rank - b.rank).map(row => row.item);
}

export type Block =
  | { kind: "user"; id: string; item: Extract<CliItem, { kind: "user" }> }
  | { kind: "assistant"; id: string; item: Extract<CliItem, { kind: "assistant" }> }
  | { kind: "activity"; id: string; items: ActivityItem[] }
  | { kind: "notice"; id: string; level: "info" | "error"; text: string; /** a model call that failed for good */ failure?: boolean };

/** The native boundary and summary may straddle two projected turns. Keep the first
 * block in place, but prefer a notice with the before/after token counts. */
function mergeCompactNotice(previous: Block | undefined, next: { level: string; text: string }) {
  if (previous?.kind !== "notice" || previous.level !== "info" || next.level !== "info" ||
    !isCliCompactNotice(previous.text) || !isCliCompactNotice(next.text)) return false;
  if (previous.text === CLI_COMPACT_TEXT) previous.text = next.text;
  return true;
}

const ERROR_REPEAT_SUFFIX = /^(.*)（×(\d+)）$/;

function splitErrorRepeat(text: string): { base: string; count: number } {
  const match = ERROR_REPEAT_SUFFIX.exec(text);
  if (!match) return { base: text, count: 1 };
  const count = Number(match[2]);
  return Number.isInteger(count) && count >= 2 ? { base: match[1], count } : { base: text, count: 1 };
}

function mergeErrorNotice(previous: Block | undefined, text: string, failure: boolean): boolean {
  if (previous?.kind !== "notice" || previous.level !== "error") return false;
  const prev = splitErrorRepeat(previous.text);
  const next = splitErrorRepeat(text);
  if (prev.base !== next.base) return false;
  previous.text = `${prev.base}（×${prev.count + next.count}）`;
  if (failure) previous.failure = true;
  return true;
}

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
        if (mergeCompactNotice(blocks.at(-1), item)) break;
        const reason = item.level === "error" ? modelFailureReason(item.text) : null;
        const text = reason ? "模型调用失败：" + reason : item.text;
        if (item.level === "error" && mergeErrorNotice(blocks.at(-1), text, Boolean(reason))) break;
        blocks.push(reason
          ? { kind: "notice", id: item.id, level: "error", text, failure: true }
          : { kind: "notice", id: item.id, level: item.level, text });
        break;
      }
      case "turn":
        if (item.phase === "aborted") blocks.push({ kind: "notice", id: item.id, level: "info", text: "已中断" });
        break;
    }
  }
  return blocks;
}

export interface ConversationTurn {
  id: string;
  info: CliTurnInfo;
  blocks: Block[];
  conclusion?: string;
  /** Old Core supplies these inline. Never request its unscoped detail endpoint. */
  legacyDetails?: CliItem[];
}

/** Keep Core's projection intact, including multiple users, tentative replies and
 * artifacts. Only classify raw records when an older Core ignored `view`. */
export function conversationTurns(items: readonly CliItem[], active: boolean): ConversationTurn[] {
  const turns: ConversationTurn[] = [];
  let pending: CliItem[] = [];
  let marker: CliItem | undefined;
  let projectedId: string | undefined;
  let previous: Block | undefined;
  function finish(live: boolean, end?: Extract<CliItem, { kind: "turn" }>) {
    const id = projectedId ?? marker?.id ?? pending[0]?.id ?? end?.id;
    const rows = pending;
    const startedAt = marker?.ts || rows[0]?.ts || 0;
    pending = [];
    marker = undefined;
    projectedId = undefined;
    if (!id || (!rows.length && end?.phase !== "aborted")) return;
    let info = rows.find(item => item.turnInfo)?.turnInfo;
    let legacyDetails: CliItem[] | undefined;
    let visible = rows;
    if (info) {
      let recoveredInSegment = info.state === "ended" && info.hasDetails;
      const droppedErrors = new Set<number>();
      for (let index = rows.length - 1; index >= 0; index--) {
        const item = rows[index];
        if (item.kind === "user" && !isCliCommandRecord(item.text) && !isInterruptRecord(item.text)) {
          recoveredInSegment = false;
        } else if (item.kind === "assistant" && item.text.trim().length > 0) {
          recoveredInSegment = true;
        } else if (item.kind === "notice" && item.level === "error" && recoveredInSegment) {
          droppedErrors.add(index);
        }
      }
      if (droppedErrors.size) visible = rows.filter((_, index) => !droppedErrors.has(index));
    } else {
      const last = rows.at(-1);
      const aborted = end?.phase === "aborted" || (last?.kind === "user" && isInterruptRecord(last.text));
      const state = aborted ? "aborted" : last?.kind === "notice" && last.level === "error" ? "failed" : live ? "running" : "ended";
      const explicit = rows.some(item => item.kind === "assistant" && item.replyPhase === "final");
      const tail = [...rows].reverse().find(item => item.kind === "tool" || item.kind === "thinking" || (item.kind === "assistant" && item.replyPhase !== "artifact"));
      const visibleErrorIndices = new Set<number>();
      {
        let recoveredInSegment = false;
        let keptUnrecovered = false;
        for (let index = rows.length - 1; index >= 0; index--) {
          const item = rows[index];
          if (item.kind === "user" && !isCliCommandRecord(item.text) && !isInterruptRecord(item.text)) {
            recoveredInSegment = false;
            keptUnrecovered = false;
          } else if (item.kind === "tool" || item.kind === "thinking" || (item.kind === "assistant" && item.text.trim().length > 0)) {
            recoveredInSegment = true;
          } else if (item.kind === "notice" && item.level === "error") {
            if (!recoveredInSegment && !keptUnrecovered) {
              visibleErrorIndices.add(index);
              keptUnrecovered = true;
            }
          }
        }
      }
      legacyDetails = [];
      visible = [];
      let preview: string | undefined;
      for (const [index, item] of rows.entries()) {
        const next = rows[index + 1];
        const beforeLocalMessage = next?.kind === "user" && (next.id.startsWith("guide:") || (live && next.id.startsWith("outbox:")));
        const keepStreamingOrAborted = item.kind === "assistant" && item.text.trim() &&
          ((live && !explicit && state === "running") || state === "aborted");
        if (item.kind === "tool" || item.kind === "thinking" || (item.kind === "notice" && item.level === "error" && !visibleErrorIndices.has(index))) {
          legacyDetails.push(item);
        } else if (keepStreamingOrAborted) {
          visible.push(item.replyPhase === "commentary" ? { ...item, replyPhase: undefined } : item);
          if (item !== tail || state === "aborted") legacyDetails.push(item);
        } else if (item.kind === "assistant" && !isGuideSnapshot(item) && item.replyPhase !== "artifact" && item.replyPhase !== "final" &&
          (explicit || (item !== tail && !beforeLocalMessage) || item.replyPhase === "commentary" || state === "failed")) {
          legacyDetails.push(item);
          if (item.kind === "assistant" && item.text.trim()) preview = item.text;
        } else visible.push(item);
      }
      info = { state, startedAt, endedAt: live ? undefined : end?.ts || last?.ts, preview, hasDetails: !!legacyDetails.length, revision: "" };
    }
    const blocks = groupItems(visible).filter(block => block.kind !== "activity" && !(block.kind === "assistant" && block.item.replyPhase === "commentary"));
    const first = blocks[0];
    if (first?.kind === "notice" && mergeCompactNotice(previous, first)) blocks.shift();
    if (info.state === "aborted" && !blocks.some(block => block.kind === "notice" || (block.kind === "user" && isInterruptRecord(block.item.text)))) {
      blocks.push({ kind: "notice", level: "info", id: `aborted:${id}`, text: "已中断" });
    }
    if (info.state === "failed" && !blocks.some(block => block.kind === "notice" && block.level === "error")) {
      blocks.push({ kind: "notice", level: "error", id: `failed:${id}`, text: "执行失败" });
    }
    previous = blocks.at(-1) ?? previous;
    // A preserved pre-guide segment is not the conclusion of the revised request.
    let start = blocks.length;
    while (start > 0) {
      const block = blocks[start - 1];
      if (block.kind === "user" && !block.id.startsWith("outbox:") && !block.id.startsWith("pending:")) break;
      start--;
    }
    const replies = blocks.slice(start).filter(block => block.kind === "assistant").filter(block => !isGuideSnapshot(block.item));
    const conclusion = replies.filter(block => block.item.replyPhase !== "artifact").at(-1) ?? replies.at(-1);
    turns.push({ id, info, blocks, conclusion: conclusion?.id, legacyDetails });
  }
  for (const raw of items) {
    const item = normalizeCliTaskItem(raw);
    if (item.turnId) {
      if (projectedId !== item.turnId) finish(false);
      projectedId = item.turnId;
    } else if (item.kind === "turn") {
      if (item.phase === "started") { finish(false); marker = item; }
      else finish(false, item);
      continue;
    } else if (!projectedId && !marker && item.kind === "user" && !item.queued && !item.id.startsWith("guide:") && !isInterruptRecord(item.text)) finish(false);
    pending.push(item);
  }
  finish(active);
  return turns;
}

/** First line of a tool's input, cut for a one-line summary. */
export function toolSummary(input: string, max = 120): string {
  const line = input.trim().split(/\r?\n/, 1)[0] ?? "";
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

/** The id the next older page ends before, or undefined with nothing loaded. */
export function oldestId(items: readonly CliItem[]): string | undefined {
  return items[0]?.turnId ?? items[0]?.id;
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
export interface PendingSend { id: string; pasteRanges?: CliPasteRange[]; text: string; at: number; known: ReadonlySet<string>; queueId?: string }

/** For comparing a sent message with its record only: a terminal can wrap it or drop a line break. */
export const plainPendingText = (text: string) => privateCliImageLinks(stripLeadingMemoryContext(unwrapPastedContent(text))).replace(/\s+/g, "");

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

/** A Codex turn may contain reasoning long before discovery marks it running.
 * Projected 'ended' (even with details) alone cannot finish a local send. */
function endsCodexWait(item: CliItem): boolean {
  const info = item.turnInfo;
  if (info?.nativeComplete || info?.state === "aborted" || info?.state === "failed") return true;
  if (item.kind === "user" && isInterruptRecord(item.text)) return true;
  if (item.kind === "notice" && item.level === "error") return true;
  if (item.kind === "assistant" && (item.replyPhase === "final" || (!item.turnId && !item.replyPhase))) return true;
  // A projected placeholder can itself be 'ended' before the prompt is recorded.
  if (item.kind === "turn" && (item.phase === "aborted" || (!info && item.phase === "ended"))) return true;
  // Older executors do not forward native boundaries. Hand off only to a live row.
  return info?.nativeComplete === undefined && info?.state === "running";
}

/** Hand off the local wait to actual turn progress or a terminal event. A
 * prompt alone can be projected as ended before discovery sees the CLI run. */
export function hasNewAgentItem(items: readonly CliItem[], known: ReadonlySet<string>, engine?: CliEngine): boolean {
  const start = lastKnownIndex(items, known) + 1;
  for (let i = start; i < items.length; i++) {
    const item = items[i];
    if (engine === "codex") {
      if (endsCodexWait(item)) return true;
      continue;
    }
    if (isNewAgentItem(item, known)) return true;
    if (item.kind === "turn" && item.phase !== "started") return true;
    if (item.kind === "user" && isInterruptRecord(item.text)) return true;
    const info = item.turnInfo;
    if (info && (info.state !== "ended" || info.hasDetails)) return true;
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
