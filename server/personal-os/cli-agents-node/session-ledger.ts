// Canonical watermark-based transcript overlay ledger and incremental stream differ.
//
// Replaces the legacy 200-item text-matching lookback window and blind 40-item `reset: true`
// polling diff with two deterministic invariants:
//   1. Persisted unit U (Pi active path index, AGY `step_index`, ZCode `message.sequence`; U >= 0) occupies
//      monotonic `seq` in `[(U + 1) * 1000, (U + 1) * 1000 + 499]`.
//   2. Ephemeral live overlay turns anchored after `baseUnit` (`>= -1`) occupy
//      `seq` in `[(baseUnit + 1) * 1000 + 500, (baseUnit + 1) * 1000 + 999]`, strictly
//      after `baseUnit` and strictly before `baseUnit + 1`.
//
// Because ordering and convergence are governed solely by native integer watermarks and
// monotonic `seq`, turns never teleport to the bottom, never collide on identical text,
// never truncate later persisted turns, and converge live->persisted via atomic
// `{ epoch, removeIds, items }` deltas instead of `reset: true`.
import { MAX_ITEMS_PER_MESSAGE, type CliItem } from "../../../shared/cli-agents.ts";
import type { ReaderPage } from "./reader.ts";

export const OVERLAY_SEQ_STRIDE = 1000;
export const OVERLAY_SEQ_OFFSET = 500;
export const OVERLAY_SEQ_MAX_SLOTS = 499;

export interface OverlayTurn {
  /** Monotonic persisted unit (`step_index` / `message.sequence`) observed right before send (`-1` if empty). */
  baseUnit: number;
  /** Next free live slot inside `[0, OVERLAY_SEQ_MAX_SLOTS]` for this turn. */
  nextSlot: number;
  startedAt: number;
  endedAt?: number;
  stopping: boolean;
  completed: boolean;
  error?: string;
  items: CliItem[];
}

export interface ReconcileOverlayOptions {
  /** Highest persisted unit currently on disk (`-1` if none). */
  persistedWatermark: number;
  /** Whether persisted history has older items before `persistedItems[0]`. */
  hasOlderPersisted: boolean;
  /** Grace period after a turn ends (stopping or tool-only) before settling to disk (ms). */
  settleGraceMs?: number;
  now?: number;
}

/** True when `seq` lies inside the reserved `[+500, +999]` ephemeral live overlay band. */
export function isOverlaySeq(seq: number | undefined): boolean {
  return seq !== undefined && seq >= OVERLAY_SEQ_OFFSET && (seq % OVERLAY_SEQ_STRIDE) >= OVERLAY_SEQ_OFFSET;
}

/** Extracts the persisted native unit (`step_index` / `message.sequence`) from a persisted item's `seq`. */
export function persistedUnitOf(item: CliItem): number | undefined {
  if (item.seq === undefined || item.seq < OVERLAY_SEQ_STRIDE) return undefined;
  if (isOverlaySeq(item.seq)) return undefined;
  return Math.floor(item.seq / OVERLAY_SEQ_STRIDE) - 1;
}

/** Computes the next monotonic `seq` for a live item appended to `turn`, strictly between `baseUnit` and `baseUnit + 1`. */
export function allocateOverlaySeq(turn: OverlayTurn, priorTurns: readonly OverlayTurn[] = []): number {
  let slot = turn.nextSlot;
  for (const prior of priorTurns) {
    if (prior !== turn && prior.baseUnit === turn.baseUnit && prior.nextSlot > slot) {
      slot = prior.nextSlot;
    }
  }
  const clamped = Math.min(slot, OVERLAY_SEQ_MAX_SLOTS);
  turn.nextSlot = clamped + 1;
  return (turn.baseUnit + 1) * OVERLAY_SEQ_STRIDE + OVERLAY_SEQ_OFFSET + clamped;
}

function itemSeqKey(item: CliItem): number {
  return item.seq ?? 0;
}

/** Reconciles persisted items with in-memory live overlay turns using ONLY deterministic
 * native watermarks (`baseUnit` vs `persistedUnitOf(item)`). Zero text matching, zero
 * 200-item lookback requirement. */
export function reconcileOverlayTurns<T extends OverlayTurn>(
  persistedItems: readonly CliItem[],
  overlays: readonly T[],
  options: ReconcileOverlayOptions,
): { items: CliItem[]; settled: Set<T> } {
  const settled = new Set<T>();
  if (!overlays.length) return { items: [...persistedItems], settled };

  const graceMs = options.settleGraceMs ?? 4_000;
  const now = options.now ?? Date.now();
  const watermark = options.persistedWatermark;

  let minPersistedUnit: number | undefined;
  for (const item of persistedItems) {
    const unit = persistedUnitOf(item);
    if (unit !== undefined) {
      minPersistedUnit = unit;
      break;
    }
  }

  // First determine each overlay turn's exclusive persisted unit span `(baseUnit, upperUnit]`.
  // Each turn owns persisted units strictly greater than its `baseUnit` and <= the next turn's `baseUnit`.
  const suppressedRanges: Array<{ fromExclusive: number; toInclusive: number }> = [];
  const activeOverlays: T[] = [];

  for (let i = 0; i < overlays.length; i++) {
    const turn = overlays[i]!;
    if (!turn.items.length) {
      if (turn.completed) settled.add(turn);
      continue;
    }
    const nextTurn = overlays[i + 1];
    const upperUnit = nextTurn ? nextTurn.baseUnit : Number.POSITIVE_INFINITY;

    // Collect persisted items visible in `persistedItems` that fall inside this turn's unit span.
    const inSpan: CliItem[] = [];
    let spanUserCount = 0;
    let firstSpanUserUnit: number | undefined;
    let laterSpanUserUnit: number | undefined;
    const expectedUsers = turn.items.filter((item) => item.kind === "user").length;
    for (const item of persistedItems) {
      const unit = persistedUnitOf(item);
      if (unit === undefined || unit <= turn.baseUnit || unit > upperUnit) continue;
      if (item.kind === "user") {
        spanUserCount += 1;
        if (firstSpanUserUnit === undefined) firstSpanUserUnit = unit;
        else if (spanUserCount > expectedUsers && laterSpanUserUnit === undefined) {
          laterSpanUserUnit = unit;
          break;
        }
      }
      inSpan.push(item);
    }

    const effectiveUpper = laterSpanUserUnit !== undefined ? laterSpanUserUnit - 1 : upperUnit;
    const hasPersistedPastBase = watermark > turn.baseUnit;
    const hasLaterPersistedUser = laterSpanUserUnit !== undefined;
    const hasLaterOverlay = i < overlays.length - 1;
    const slidBeforePage =
      options.hasOlderPersisted &&
      minPersistedUnit !== undefined &&
      turn.baseUnit + 1 < minPersistedUnit;

    // 1. Completed turn already slid before the requested page window: settle immediately, never append.
    if (turn.completed && slidBeforePage) {
      settled.add(turn);
      continue;
    }

    // 2. Check convergence for completed turns that have persisted units past `baseUnit`.
    if (turn.completed && hasPersistedPastBase) {
      const persistedReply = inSpan.filter((item) => item.kind !== "user");
      const lastLiveAssistant = turn.items.findLast((item) => item.kind === "assistant");
      const persistedHasAssistant =
        lastLiveAssistant?.kind === "assistant"
          ? persistedReply.some((item) => item.kind === "assistant" && item.text.trim() === lastLiveAssistant.text.trim())
          : persistedReply.some((item) => item.kind === "assistant");
      const liveActivity = turn.items.filter((item) => item.kind === "tool" || item.kind === "thinking").length;
      const persistedActivity = persistedReply.filter((item) => item.kind === "tool" || item.kind === "thinking").length;
      const graceElapsed = turn.endedAt !== undefined && now - turn.endedAt >= graceMs;

      const errorPersisted = turn.completed && !turn.error && turn.items.some(i => i.kind === "notice" && i.level === "error") &&
        persistedReply.some(i => i.kind === "notice" && i.level === "error");
      const normalCaughtUp =
        !turn.error &&
        !turn.stopping &&
        (lastLiveAssistant?.kind === "assistant"
          ? persistedHasAssistant || graceElapsed
          : turn.items.length === 1 || persistedHasAssistant || (liveActivity > 0 && persistedActivity >= liveActivity) || graceElapsed);

      const stoppingCaughtUp =
        turn.stopping &&
        !turn.error &&
        (persistedReply.length > 0 || hasLaterPersistedUser || hasLaterOverlay || graceElapsed);

      // A completed non-error turn is always superseded once a later persisted user turn or overlay exists.
      // An unpersisted errored turn stays pinned at its exact `baseUnit` overlay seq until it slides off the page.
      const superseded = (hasLaterPersistedUser || hasLaterOverlay) && !turn.error;

      if (errorPersisted || normalCaughtUp || stoppingCaughtUp || superseded) {
        settled.add(turn);
        continue;
      }
    }

    // Active / non-error live turn: suppress any partial persisted records within its own unit span
    // so the user never sees duplicate live+persisted entries simultaneously. Errored unpersisted
    // turns never suppress later persisted turns.
    if (hasPersistedPastBase && !turn.error) {
      suppressedRanges.push({ fromExclusive: turn.baseUnit, toInclusive: effectiveUpper });
    }
    activeOverlays.push(turn);
  }

  // Merge remaining persisted items + active overlay items strictly by canonical `seq`.
  const merged: CliItem[] = [];
  for (const item of persistedItems) {
    const unit = persistedUnitOf(item);
    if (unit !== undefined && suppressedRanges.some((r) => unit > r.fromExclusive && unit <= r.toInclusive)) {
      continue;
    }
    merged.push(item);
  }
  for (const turn of activeOverlays) {
    // Only include an active overlay if it belongs at or after the page's lower bound
    // (avoid leaking an old unpersisted error turn into a newer page if older history exists).
    const firstSeq = turn.items[0]?.seq;
    const minPageSeq = persistedItems[0]?.seq;
    if (options.hasOlderPersisted && firstSeq !== undefined && minPageSeq !== undefined && firstSeq < minPageSeq) {
      continue;
    }
    merged.push(...turn.items);
  }

  merged.sort((a, b) => itemSeqKey(a) - itemSeqKey(b) || a.ts - b.ts);
  return { items: merged, settled };
}

/** Shared AGY/ZCode cursor. A live turn may be much longer than a raw page.
 * When walking past its prompt, seek back to the actual base watermark; paging
 * immediately before a suppressed partial export would repeat that same turn. */
export async function overlayPage<T extends OverlayTurn>(
  read: (options: { before?: string; limit: number }) => Promise<ReaderPage>,
  watermark: () => number | Promise<number>,
  session: { tails: T[] } | undefined,
  options: { before?: string; limit: number },
): Promise<ReaderPage> {
  const tails = session?.tails;
  const { before, limit } = options;
  if (!tails?.length || (before && !tails.some(turn => turn.items.some(item => item.id === before)))) return read(options);
  const active = tails.at(-1)!;
  if (!active.completed) {
    const end = before === undefined ? active.items.length : active.items.findIndex(item => item.id === before);
    if (end >= limit) {
      return { items: active.items.slice(end - limit, end), more: end > limit || active.baseUnit >= 0 || tails.length > 1 };
    }
  }
  let persisted = await read({ limit });
  const visited = new Set<string>();
  while (!active.completed && persisted.more && persisted.items.length) {
    const first = persisted.items[0];
    if ((persistedUnitOf(first) ?? -1) <= active.baseUnit || visited.has(first.id)) break;
    visited.add(first.id);
    // These are part of the still-live export. Only the page that crosses its
    // base is needed; the complete live overlay already holds this tail.
    persisted = await read({ before: first.id, limit: MAX_ITEMS_PER_MESSAGE });
  }
  const persistedWatermark = await watermark();
  // The runtime can finish while the older pages are in flight; settle against
  // the actual latest page, never against a stale slice near the base.
  if (visited.size && active.completed) persisted = await read({ limit });
  const { items, settled } = reconcileOverlayTurns(persisted.items, tails, {
    persistedWatermark, hasOlderPersisted: persisted.more,
  });
  if (session && settled.size) session.tails = session.tails.filter(turn => !settled.has(turn));
  const at = before === undefined ? items.length : items.findIndex(item => item.id === before);
  if (at < 0) return read(options);
  const slice = items.slice(Math.max(0, at - limit), at);
  if (slice.length < limit && persisted.more && persisted.items.length) {
    const prefix = await read({ before: persisted.items[0].id, limit: limit - slice.length });
    return { items: [...prefix.items, ...slice], more: prefix.more };
  }
  return { items: slice, more: at > limit || persisted.more };
}

export interface SessionDiffUpdate {
  epoch: number;
  items: CliItem[];
  removeIds?: string[];
  reset?: boolean;
  more?: boolean;
}

const MAX_TRACKED_EMITTED = 500;

/** Computes minimal `(epoch, items, removeIds)` updates for a polled/pushed session stream.
 *
 * Unlike a naive 40-item prefix diff, replacing ephemeral `live:*` items with persisted
 * native items inside the active tail emits an atomic `{ epoch, removeIds, items }` delta
 * at the SAME epoch — never `reset: true`. `epoch` increments ONLY on genuine persisted
 * truncation/rewind. */
export class SessionStreamDiff {
  private epoch: number;
  private initialized = false;
  private readonly hasOverlays: boolean;
  private readonly emitted = new Map<string, { json: string; seq: number; overlay: boolean }>();
  private maxPersistedSeq = 0;

  constructor(options: { hasOverlays?: boolean; initialEpoch?: number; checkpoint?: number } = {}) {
    this.epoch = options.initialEpoch ?? 1;
    this.hasOverlays = options.hasOverlays ?? false;
    this.maxPersistedSeq = options.checkpoint ?? 0;
  }

  /** No raw items or transient overlay ids survive a closed subscription. */
  get checkpoint(): number { return this.maxPersistedSeq; }

  get currentEpoch(): number {
    return this.epoch;
  }

  /** Computes the next wire update for `nextItems`, or `null` when nothing changed. */
  advance(nextItems: readonly CliItem[], more: boolean): SessionDiffUpdate | null {
    const deduped: CliItem[] = [];
    const nextMap = new Map<string, { item: CliItem; json: string; seq: number; overlay: boolean }>();
    let minNextSeq = Number.POSITIVE_INFINITY;
    let nextMaxPersistedSeq = 0;

    for (const item of nextItems) {
      if (nextMap.has(item.id)) continue;
      const seq = item.seq ?? 0;
      const overlay = this.hasOverlays && isOverlaySeq(item.seq);
      const json = JSON.stringify(item);
      deduped.push(item);
      nextMap.set(item.id, { item, json, seq, overlay });
      if (seq > 0 && seq < minNextSeq) minNextSeq = seq;
      if (!overlay && seq > nextMaxPersistedSeq) nextMaxPersistedSeq = seq;
    }

    // Genuine rewind/truncation: persisted high-water mark shrank or all items disappeared.
    const persistedShrank =
      (this.maxPersistedSeq > 0 && nextMaxPersistedSeq > 0 && nextMaxPersistedSeq < this.maxPersistedSeq) ||
      (this.maxPersistedSeq > 0 && deduped.length === 0);

    if (!this.initialized) {
      this.initialized = true;
      if (persistedShrank) this.epoch += 1;
      this.resetTracking(nextMap, more && !nextMaxPersistedSeq ? this.maxPersistedSeq : nextMaxPersistedSeq);
      return { epoch: this.epoch, items: deduped, reset: true, ...(more ? { more: true } : {}) };
    }

    // Fallback check when items lack `seq` (legacy source): check prefix continuity only for non-sequenced items.
    const hasSeq = minNextSeq < Number.POSITIVE_INFINITY;
    if (persistedShrank || !hasSeq) {
      if (!hasSeq && this.sameUnsequenced(nextMap)) return null;
      if (persistedShrank) this.epoch += 1;
      this.resetTracking(nextMap, nextMaxPersistedSeq);
      return { epoch: this.epoch, items: deduped, reset: true, ...(more ? { more: true } : {}) };
    }

    // Atomic incremental delta at the SAME epoch:
    // - `removeIds`: tracked items inside the active tail (`seq >= minNextSeq`) no longer present
    //   (e.g. ephemeral live overlay items replaced by persisted native steps).
    // - `changed`: items that are new or whose content changed.
    const removeIds: string[] = [];
    for (const [id, prev] of this.emitted) {
      if (nextMap.has(id)) continue;
      if (prev.seq >= minNextSeq) {
        removeIds.push(id);
      } else if (prev.overlay && nextMaxPersistedSeq > prev.seq) {
        removeIds.push(id);
      }
    }

    const changed: CliItem[] = [];
    for (const [id, entry] of nextMap) {
      const prev = this.emitted.get(id);
      if (!prev || prev.json !== entry.json) changed.push(entry.item);
    }

    if (!changed.length && !removeIds.length) return null;

    for (const id of removeIds) this.emitted.delete(id);
    for (const [id, entry] of nextMap) {
      this.emitted.set(id, { json: entry.json, seq: entry.seq, overlay: entry.overlay });
    }
    if (nextMaxPersistedSeq > this.maxPersistedSeq) this.maxPersistedSeq = nextMaxPersistedSeq;
    this.trimEmitted();

    return {
      epoch: this.epoch,
      items: changed,
      ...(removeIds.length ? { removeIds } : {}),
    };
  }

  private resetTracking(
    nextMap: Map<string, { item: CliItem; json: string; seq: number; overlay: boolean }>,
    nextMaxPersistedSeq: number,
  ): void {
    this.emitted.clear();
    for (const [id, entry] of nextMap) {
      this.emitted.set(id, { json: entry.json, seq: entry.seq, overlay: entry.overlay });
    }
    this.maxPersistedSeq = nextMaxPersistedSeq;
  }

  private sameUnsequenced(nextMap: Map<string, { json: string }>): boolean {
    if (nextMap.size !== this.emitted.size) return false;
    const nextKeys = [...nextMap.keys()];
    const prevKeys = [...this.emitted.keys()];
    return nextKeys.every((id, idx) => id === prevKeys[idx] && nextMap.get(id)?.json === this.emitted.get(id)?.json);
  }

  private trimEmitted(): void {
    if (this.emitted.size <= MAX_TRACKED_EMITTED) return;
    const ordered = [...this.emitted.entries()].sort((a, b) => a[1].seq - b[1].seq);
    const excess = ordered.length - MAX_TRACKED_EMITTED;
    for (let i = 0; i < excess; i++) {
      this.emitted.delete(ordered[i]![0]);
    }
  }
}
