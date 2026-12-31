// Bounded, scope- and session-isolated in-memory staging queue for managed
// `cli.team.call` submissions while Core is briefly restarting (Phase 1).
//
// Design invariants:
// - Covers ONLY safe collaboration submission commands (`report`, `ask`,
//   `escalate`, `note`, `reply`, and pinned non-steer `send`). Side-effecting commands
//   (`start`, `approve`, `stop`, `decide`, `done`, `send --steer`), read-only
//   queries, and native-session calls are NEVER auto-staged or auto-replayed.
// - Strictly distinguishes confirmed `not_sent` from `ack_lost` (sent on a
//   Core confirmed to support durable `cli_team_call_receipts`).
// - Preserves original caller `ref`, `scopeKey`, `scopeEpoch`, `requestId`,
//   and per-session FIFO order across consecutive disconnects.
// - Never stores credentials/tokens and never embeds sensitive request bodies
//   in error strings or diagnostics.
import type { CliSessionRef } from "../../../shared/cli-agents.ts";
import { isTeamBindingId } from "../../../shared/cli-team.ts";
import type { HookTeamResult } from "./hooks.ts";

/** Collaboration submission commands eligible for offline staging & receipt-backed replay. */
export const OFFLINE_STAGEABLE_TEAM_COMMANDS: ReadonlySet<string> = new Set([
  "report",
  "ask",
  "escalate",
  "note",
  "reply",
  "send",
]);

export const DEFAULT_TEAM_CALL_TIMEOUT_MS = 60_000;
export const DEFAULT_TEAM_QUEUE_MAX_TOTAL = 64;
export const DEFAULT_TEAM_QUEUE_MAX_PER_SESSION = 8;
export const DEFAULT_TEAM_QUEUE_MAX_BYTES = 512 * 1024;

export type TeamCallDeliveryState = "not_sent" | "ack_lost";

export interface TeamCallQueueLimits {
  maxTotal?: number;
  maxPerSession?: number;
  maxBytes?: number;
}

export interface TeamCallQueueOptions extends TeamCallQueueLimits {
  now?: () => number;
  onSizeChange?: () => void;
}

export interface QueuedTeamCall {
  readonly seq: number;
  readonly scopeKey: string;
  readonly scopeEpoch: number;
  readonly ref: CliSessionRef;
  readonly command: string;
  readonly args: Record<string, unknown>;
  readonly payloadBytes: number;
  readonly requestId: string | undefined;
  readonly deliveryState: TeamCallDeliveryState;
  readonly verifiedLiveAtEnqueue: boolean;
  readonly terminalLaunchId?: string | null;
  readonly enqueuedAt: number;
  readonly deadlineAt: number;
  readonly notBefore: number;
  readonly retryableAttempts: number;
  readonly signal?: AbortSignal;
  readonly resolve: (result: HookTeamResult) => void;
}

interface InternalQueuedEntry extends QueuedTeamCall {
  timer: NodeJS.Timeout;
  cleanupAbort?: () => void;
}

export interface EnqueueTeamCallInput {
  seq?: number;
  scopeKey: string;
  scopeEpoch: number;
  ref: CliSessionRef;
  command: string;
  args: Record<string, unknown>;
  payloadBytes?: number;
  requestId: string | undefined;
  deliveryState: TeamCallDeliveryState;
  verifiedLiveAtEnqueue: boolean;
  terminalLaunchId?: string | null;
  enqueuedAt?: number;
  deadlineAt: number;
  notBefore?: number;
  retryableAttempts?: number;
  signal?: AbortSignal;
  resolve: (result: HookTeamResult) => void;
}

export type EnqueueTeamCallResult =
  | { ok: true; entry: QueuedTeamCall }
  | { ok: false; reason: "queue_full" | "session_full" | "bytes_full" | "invalid_args" | "expired" | "aborted" };

export interface CancelTeamCallsReason {
  notSentError: string;
  unknownError: string;
  notSentData?: Record<string, unknown>;
}

/**
 * Returns true only for managed-session collaboration commands safe to stage
 * locally across a short Core restart and replay using Core's durable receipts.
 * Explicitly rejects `start`, `approve`, `stop`, `decide`, `done`, `send --steer`,
 * read-only commands, and native-session calls.
 */
export function isOfflineStageableTeamCommand(
  command: string,
  args: Record<string, unknown>,
  options?: { native?: boolean; deliveryState?: TeamCallDeliveryState },
): boolean {
  if (options?.native === true) return false;
  if (!OFFLINE_STAGEABLE_TEAM_COMMANDS.has(command)) return false;
  if (command === "send") {
    // Real-time steer targets a live turn and explicitly forbids queue fallback.
    if (args.mode === "steer" || args.steer === true) return false;
    // A lead terminal and a short worker name can both survive a run
    // transition. Only Core can verify this complete target on first delivery.
    if (options?.deliveryState !== "ack_lost") {
      return isTeamBindingId(args.runId) && isTeamBindingId(args.workerId) && isTeamBindingId(args.assignmentId);
    }
  }
  return true;
}

/** A lost ACK is a receipt query only. Retain the authenticated caller
 * generation but never the old message, target name or other effects. */
export function teamReceiptArgs(args: Record<string, unknown>): Record<string, unknown> {
  return { _receiptOnly: true, ...(args._teamBinding !== undefined ? { _teamBinding: args._teamBinding } : {}) };
}

/** Creates an immutable plain-JSON snapshot of `args` and measures its UTF-8 byte size. */
export function snapshotTeamArgs(args: Record<string, unknown>): { args: Record<string, unknown>; bytes: number } | null {
  try {
    const serialized = JSON.stringify(args);
    if (typeof serialized !== "string") return null;
    const bytes = Buffer.byteLength(serialized, "utf8");
    const parsed = JSON.parse(serialized) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    return { args: parsed as Record<string, unknown>, bytes };
  } catch {
    return null;
  }
}

/** Canonical explicit `unknown` result (never includes sensitive request body). */
export function buildTeamUnknownResult(requestId: string | undefined, detail: string): HookTeamResult {
  const error = requestId && !detail.includes(requestId) ? `${detail}（requestId: ${requestId}）` : detail;
  return {
    ok: false,
    status: "unknown",
    uncertain: true,
    ...(requestId ? { requestId } : {}),
    error,
  };
}

/** Canonical confirmed `not_sent` result (distinct from `unknown` and `ok`). */
export function buildTeamNotSentResult(
  requestId: string | undefined,
  error: string,
  extraData?: Record<string, unknown>,
): HookTeamResult {
  return {
    ok: false,
    ...(requestId ? { requestId } : {}),
    error,
    data: { notSent: true, ...extraData },
  };
}

function sessionBucketKey(scopeKey: string, ref: CliSessionRef): string {
  return `${scopeKey}\0${ref}`;
}

/**
 * Bounded, identity-isolated FIFO queue for staged `cli.team.call` requests.
 * Per-session in-flight tracking serializes replay per `(scopeKey, ref)` while
 * allowing independent sessions to flush in parallel once Core sync completes.
 */
export class TeamCallQueue {
  private readonly maxTotal: number;
  private readonly maxPerSession: number;
  private readonly maxBytes: number;
  private readonly now: () => number;
  private readonly onSizeChange?: () => void;
  private readonly entries: InternalQueuedEntry[] = [];
  private readonly inFlightBySession = new Map<string, string>();
  private seqCounter = 0;
  private bufferedBytes = 0;

  constructor(options: TeamCallQueueOptions = {}) {
    this.maxTotal = Math.max(1, Math.floor(options.maxTotal ?? DEFAULT_TEAM_QUEUE_MAX_TOTAL));
    this.maxPerSession = Math.max(1, Math.floor(options.maxPerSession ?? DEFAULT_TEAM_QUEUE_MAX_PER_SESSION));
    this.maxBytes = Math.max(1024, Math.floor(options.maxBytes ?? DEFAULT_TEAM_QUEUE_MAX_BYTES));
    this.now = options.now ?? Date.now;
    this.onSizeChange = options.onSizeChange;
  }

  get size(): number {
    return this.entries.length;
  }

  get totalBytes(): number {
    return this.bufferedBytes;
  }

  nextSeq(): number {
    this.seqCounter += 1;
    return this.seqCounter;
  }

  countForSession(scopeKey: string, ref: CliSessionRef): number {
    let count = 0;
    for (const entry of this.entries) {
      if (entry.scopeKey === scopeKey && entry.ref === ref) count += 1;
    }
    return count;
  }

  hasQueuedForSession(scopeKey: string, ref: CliSessionRef): boolean {
    return this.entries.some((entry) => entry.scopeKey === scopeKey && entry.ref === ref);
  }

  hasSessionInFlight(scopeKey: string, ref: CliSessionRef): boolean {
    return this.inFlightBySession.has(sessionBucketKey(scopeKey, ref));
  }

  /** True when `(scopeKey, ref)` has queued items or an active replaying call (blocks newer calls from overtaking). */
  hasPendingWorkForSession(scopeKey: string, ref: CliSessionRef): boolean {
    return this.hasQueuedForSession(scopeKey, ref) || this.hasSessionInFlight(scopeKey, ref);
  }

  markSessionInFlight(scopeKey: string, ref: CliSessionRef, callId: string): void {
    this.inFlightBySession.set(sessionBucketKey(scopeKey, ref), callId);
  }

  clearSessionInFlight(scopeKey: string, ref: CliSessionRef, callId?: string): void {
    const key = sessionBucketKey(scopeKey, ref);
    if (callId === undefined || this.inFlightBySession.get(key) === callId) {
      this.inFlightBySession.delete(key);
    }
  }

  clearAllInFlight(): void {
    this.inFlightBySession.clear();
  }

  /** Returns entries ordered by ascending `seq` (oldest first). */
  snapshot(): readonly QueuedTeamCall[] {
    return this.entries.slice();
  }

  enqueue(input: EnqueueTeamCallInput): EnqueueTeamCallResult {
    if (input.signal?.aborted) {
      return { ok: false, reason: "aborted" };
    }
    const now = this.now();
    const remainingMs = input.deadlineAt - now;
    if (remainingMs <= 0) {
      return { ok: false, reason: "expired" };
    }
    if (this.entries.length >= this.maxTotal) {
      return { ok: false, reason: "queue_full" };
    }
    if (this.countForSession(input.scopeKey, input.ref) >= this.maxPerSession) {
      return { ok: false, reason: "session_full" };
    }
    if (!isOfflineStageableTeamCommand(input.command, input.args, input) ||
        (input.deliveryState === "ack_lost" && !isTeamBindingId(input.requestId))) {
      return { ok: false, reason: "invalid_args" };
    }
    const snap = input.deliveryState === "ack_lost"
      ? snapshotTeamArgs(teamReceiptArgs(input.args))
      : input.payloadBytes !== undefined
        ? { args: input.args, bytes: input.payloadBytes }
        : snapshotTeamArgs(input.args);
    if (!snap) return { ok: false, reason: "invalid_args" };
    if (this.bufferedBytes + snap.bytes > this.maxBytes) {
      return { ok: false, reason: "bytes_full" };
    }

    const seq = input.seq ?? this.nextSeq();
    if (seq > this.seqCounter) this.seqCounter = seq;

    const entry: InternalQueuedEntry = {
      seq,
      scopeKey: input.scopeKey,
      scopeEpoch: input.scopeEpoch,
      ref: input.ref,
      command: input.command,
      args: snap.args,
      payloadBytes: snap.bytes,
      requestId: input.requestId,
      deliveryState: input.deliveryState,
      verifiedLiveAtEnqueue: input.verifiedLiveAtEnqueue,
      ...(input.terminalLaunchId !== undefined ? { terminalLaunchId: input.terminalLaunchId } : {}),
      enqueuedAt: input.enqueuedAt ?? now,
      deadlineAt: input.deadlineAt,
      notBefore: input.notBefore ?? 0,
      retryableAttempts: input.retryableAttempts ?? 0,
      ...(input.signal ? { signal: input.signal } : {}),
      resolve: input.resolve,
      timer: setTimeout(() => {
        const taken = this.take(entry.seq);
        if (!taken) return;
        taken.resolve(
          taken.deliveryState === "ack_lost"
            ? buildTeamUnknownResult(
                taken.requestId,
                "等待 Core 重连核对超时，结果未知，请运行 `nex status` 或 `nex inbox` 核对，不要盲目重试",
              )
            : buildTeamNotSentResult(taken.requestId, "等待 Core 重连超时，请求未送达，请稍后重试", {
                timedOut: true,
              }),
        );
      }, remainingMs),
    };
    entry.timer.unref?.();

    if (input.signal) {
      const onAbort = () => {
        const taken = this.take(entry.seq);
        if (!taken) return;
        taken.resolve(
          taken.deliveryState === "ack_lost"
            ? buildTeamUnknownResult(
                taken.requestId,
                "请求已取消，但之前已发出且未收到确认，结果未知，请运行 `nex status` 或 `nex inbox` 核对",
              )
            : buildTeamNotSentResult(taken.requestId, "请求已取消（未送达）", { cancelled: true }),
        );
      };
      input.signal.addEventListener("abort", onAbort, { once: true });
      entry.cleanupAbort = () => input.signal!.removeEventListener("abort", onAbort);
    }

    // Maintain strict ascending `seq` order so an `ack_lost` item re-queued on a
    // consecutive disconnect remains ahead of later `not_sent` items for the same session.
    let insertAt = this.entries.length;
    while (insertAt > 0 && this.entries[insertAt - 1]!.seq > entry.seq) {
      insertAt -= 1;
    }
    this.entries.splice(insertAt, 0, entry);
    this.bufferedBytes += entry.payloadBytes;
    this.onSizeChange?.();
    return { ok: true, entry };
  }

  /** Removes and disarms the entry identified by `seq`, handing ownership to the caller. */
  take(seq: number): QueuedTeamCall | null {
    const idx = this.entries.findIndex((entry) => entry.seq === seq);
    if (idx < 0) return null;
    const [entry] = this.entries.splice(idx, 1);
    if (!entry) return null;
    this.disarm(entry);
    this.bufferedBytes = Math.max(0, this.bufferedBytes - entry.payloadBytes);
    this.onSizeChange?.();
    return entry;
  }

  /** Cancels and settles every matching entry, strictly preserving `not_sent` vs `ack_lost` semantics. */
  cancelAll(reason: CancelTeamCallsReason, predicate?: (entry: QueuedTeamCall) => boolean): number {
    const matched: InternalQueuedEntry[] = [];
    for (let i = this.entries.length - 1; i >= 0; i -= 1) {
      const entry = this.entries[i]!;
      if (predicate && !predicate(entry)) continue;
      this.entries.splice(i, 1);
      this.disarm(entry);
      this.bufferedBytes = Math.max(0, this.bufferedBytes - entry.payloadBytes);
      matched.push(entry);
    }
    if (matched.length === 0) return 0;
    matched.reverse();
    this.onSizeChange?.();
    for (const entry of matched) {
      entry.resolve(
        entry.deliveryState === "ack_lost"
          ? buildTeamUnknownResult(entry.requestId, reason.unknownError)
          : buildTeamNotSentResult(entry.requestId, reason.notSentError, reason.notSentData),
      );
    }
    return matched.length;
  }

  cancelByScope(scopeKey: string, reason: CancelTeamCallsReason): number {
    for (const key of Array.from(this.inFlightBySession.keys())) {
      if (key.startsWith(`${scopeKey}\0`)) this.inFlightBySession.delete(key);
    }
    return this.cancelAll(reason, (entry) => entry.scopeKey === scopeKey);
  }

  cancelExceptScope(scopeKey: string, scopeEpoch: number, reason: CancelTeamCallsReason): number {
    return this.cancelAll(reason, (entry) => entry.scopeKey !== scopeKey || entry.scopeEpoch !== scopeEpoch);
  }

  cancelBySession(scopeKey: string, ref: CliSessionRef, reason: CancelTeamCallsReason): number {
    this.inFlightBySession.delete(sessionBucketKey(scopeKey, ref));
    return this.cancelAll(reason, (entry) => entry.scopeKey === scopeKey && entry.ref === ref);
  }

  private disarm(entry: InternalQueuedEntry): void {
    clearTimeout(entry.timer);
    entry.cleanupAbort?.();
    entry.cleanupAbort = undefined;
  }
}
