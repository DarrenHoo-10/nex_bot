// Agent area phase 2: per-session attention phase, read tracking ("seen") and
// input guard so Bot dispatches yield while the user is typing or just sent a
// message into the same session.
import {
  CLI_LIMITS,
  type CliAttentionPhase,
  type CliAttentionView,
} from "../../../shared/cli-agents.ts";
import { now, type CoreStore, type Row } from "../store.ts";
import type { BotLinks } from "./bot-links.ts";
import type { CliAgentHub, CliTurnEvent } from "./hub.ts";

export const ATTENTION_DEBOUNCE_MS = 300;
export const DRAFT_TTL_MS = 20_000;
export const HUMAN_SEND_COOLDOWN_MS = 30_000;
export const INPUT_GUARD_MAX_MS = 90_000;
export const INPUT_GUARD_STEP_MS = 1_000;
export const INPUT_GUARD_TIMEOUT_MESSAGE = "用户正在这个会话里输入，请稍后再发";

const PHASE_RANK: Record<CliAttentionPhase, number> = {
  error: 0,
  needs_you: 10,
  decide: 11,
  done: 20,
  working: 30,
  dispatched: 31,
  reviewing: 32,
  idle: 40,
};

const COUNTED_PHASES = new Set<CliAttentionPhase>(["error", "needs_you", "decide"]);

export interface CliAttentionSnapshot {
  sessions: CliAttentionView[];
  needsYou: number;
  unread: number;
}

export interface CliAttentionOptions {
  debounceMs?: number;
  clock?: () => number;
}

const EMPTY_SNAPSHOT_JSON = JSON.stringify({ sessions: [], needsYou: 0, unread: 0 });

export class CliAttention {
  private readonly debounceMs: number;
  private readonly clock: () => number;
  private readonly listeners = new Set<(snapshot: CliAttentionSnapshot) => void>();
  private readonly offTurnEnd: () => void;
  private readonly offList: () => void;
  private readonly offRequests: () => void;
  private readonly offSummary: () => void;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private cached: CliAttentionSnapshot | null = null;
  private dirty = true;
  private lastPublishedJson: string | null = null;
  private closed = false;

  constructor(
    private readonly store: CoreStore,
    private readonly hub: CliAgentHub,
    private readonly botLinks: BotLinks,
    private readonly changed: () => void,
    options: CliAttentionOptions = {},
  ) {
    this.debounceMs = options.debounceMs ?? ATTENTION_DEBOUNCE_MS;
    this.clock = options.clock ?? now;
    this.offTurnEnd = hub.onTurnEnd((event) => this.onTurnEnd(event));
    this.offList = hub.onList(() => this.schedule());
    this.offRequests = hub.onRequests(() => this.schedule());
    this.offSummary = hub.onSummary(() => this.schedule());
  }

  close(): void {
    this.closed = true;
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.offTurnEnd();
    this.offList();
    this.offRequests();
    this.offSummary();
    this.listeners.clear();
  }

  /** Called when BotLinks ownership or dispatch state changes. */
  notify(): void {
    this.schedule();
  }

  /** Current full attention snapshot. */
  snapshot(): CliAttentionSnapshot {
    if (!this.cached || this.dirty) {
      const next = this.compute();
      this.cached = next;
      this.dirty = false;
      if (this.lastPublishedJson === null) {
        this.lastPublishedJson = JSON.stringify(next);
      }
    }
    return this.cached;
  }

  /** Badge counts for GET /api/state (`cliAgents.needsYou`). */
  counts(): { needsYou: number; unread: number } {
    const current = this.snapshot();
    return { needsYou: current.needsYou, unread: current.unread };
  }

  /** Subscribe to snapshot changes. */
  onChange(listener: (snapshot: CliAttentionSnapshot) => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  /** Marks one session as seen at current Core time and recomputes immediately. */
  seen(key: string): void {
    if (this.closed) return;
    const at = this.clock();
    this.store.run(
      `INSERT INTO cli_session_attention(session_key, workspace_id, owner_user_id, turn_by_bot, seen_at)
       VALUES(?,?,?,0,?)
       ON CONFLICT(session_key) DO UPDATE SET seen_at=MAX(cli_session_attention.seen_at, excluded.seen_at)`,
      key,
      this.store.workspace,
      this.store.owner,
      at,
    );
    this.flush();
  }

  /** Marks all tracked sessions in this workspace as seen at current Core time and recomputes immediately. */
  seenAll(): void {
    if (this.closed) return;
    const at = this.clock();
    this.store.run(
      "UPDATE cli_session_attention SET seen_at=MAX(seen_at, ?) WHERE workspace_id=? AND owner_user_id=?",
      at,
      this.store.workspace,
      this.store.owner,
    );
    this.flush();
  }

  private onTurnEnd(event: CliTurnEvent): void {
    if (this.closed) return;
    const existing = this.store.get(
      "SELECT turn_device_ended_at FROM cli_session_attention WHERE session_key=?",
      event.key,
    );
    // Same device endedAt means a replayed turn after reconnect/restart: ignore so read turns stay read.
    if (typeof existing?.turn_device_ended_at === "number" && existing.turn_device_ended_at === event.endedAt) {
      return;
    }
    const at = this.clock();
    const byBot = this.botLinks.hasRunningDispatch(event.key) ? 1 : 0;
    const turnError = typeof event.error === "string" && event.error.length > 0
      ? event.error.slice(0, CLI_LIMITS.turnError)
      : null;
    this.store.run(
      `INSERT INTO cli_session_attention(
         session_key, workspace_id, owner_user_id,
         turn_ended_at, turn_device_ended_at, turn_reason, turn_error, turn_by_bot, seen_at
       ) VALUES(?,?,?,?,?,?,?,?,0)
       ON CONFLICT(session_key) DO UPDATE SET
         turn_ended_at=excluded.turn_ended_at,
         turn_device_ended_at=excluded.turn_device_ended_at,
         turn_reason=excluded.turn_reason,
         turn_error=excluded.turn_error,
         turn_by_bot=excluded.turn_by_bot`,
      event.key,
      this.store.workspace,
      this.store.owner,
      at,
      event.endedAt,
      event.reason,
      turnError,
      byBot,
    );
    this.schedule();
  }

  private schedule(): void {
    if (this.closed) return;
    this.dirty = true;
    if (this.timer !== null) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = null;
      this.recompute();
    }, this.debounceMs);
    this.timer.unref?.();
  }

  /** Cancels any pending debounce timer and recomputes/publishes right away. */
  flush(): void {
    if (this.closed) return;
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.dirty = true;
    this.recompute();
  }

  private recompute(): void {
    if (this.closed) return;
    const next = this.compute();
    this.cached = next;
    this.dirty = false;
    const digest = JSON.stringify(next);
    const previous = this.lastPublishedJson ?? EMPTY_SNAPSHOT_JSON;
    this.lastPublishedJson = digest;
    if (digest === previous) return;
    for (const listener of Array.from(this.listeners)) {
      try { listener(next); } catch { /* a broken listener must not stop the others */ }
    }
    this.changed();
  }

  private compute(): CliAttentionSnapshot {
    const at = this.clock();
    const listed = this.hub.list().sessions;
    const visible = listed.filter((session) => !session.hidden && !session.archived);
    const { owners, dispatches } = this.botLinks.attentionData(visible);
    const asked = new Set(
      this.store
        .all("SELECT DISTINCT session_key FROM cli_agent_requests WHERE status='pending'")
        .map((row) => String(row.session_key)),
    );
    for (const card of this.hub.secretRequestsProvider?.() ?? []) asked.add(card.key);

    const existingRows = new Map<string, Row>();
    for (const row of this.store.all(
      "SELECT * FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=?",
      this.store.workspace,
      this.store.owner,
    )) {
      existingRows.set(String(row.session_key), row);
    }

    const views: CliAttentionView[] = [];
    const updates: Array<{ key: string; phase: CliAttentionPhase; since: number }> = [];
    let needsYou = 0;
    let unread = 0;

    for (const session of visible) {
      const row = existingRows.get(session.key);
      const owner = owners.get(session.key);
      const dispatch = dispatches.get(session.key);
      const turnEndedAt = typeof row?.turn_ended_at === "number" ? row.turn_ended_at : null;
      const seenAt = typeof row?.seen_at === "number" ? row.seen_at : 0;
      const turnByBot = Number(row?.turn_by_bot ?? 0) === 1;
      const turnReason = typeof row?.turn_reason === "string" ? row.turn_reason : null;
      const turnError = typeof row?.turn_error === "string" && row.turn_error.length > 0 ? row.turn_error : undefined;
      const unseenHumanTurn = turnEndedAt !== null && turnEndedAt > seenAt && !turnByBot;

      let phase: CliAttentionPhase;
      if (session.online && (session.state === "waiting" || asked.has(session.key))) {
        phase = "needs_you";
      } else if (dispatch?.status === "needs_user") {
        phase = "decide";
      } else if (turnReason === "error" && unseenHumanTurn && session.state !== "running") {
        phase = "error";
      } else if (dispatch?.status === "running") {
        phase = "dispatched";
      } else if (session.state === "running") {
        phase = "working";
      } else if (dispatch?.status === "reviewing") {
        phase = "reviewing";
      } else if (unseenHumanTurn) {
        phase = "done";
      } else {
        phase = "idle";
      }

      const inSnapshot = phase !== "idle" || owner !== undefined || dispatch !== undefined;
      const prevPhase = typeof row?.phase === "string" ? row.phase : null;
      const prevSince = typeof row?.phase_since === "number" ? row.phase_since : null;
      let since: number;
      if (prevPhase === phase && prevSince !== null) {
        since = prevSince;
      } else {
        since = at;
        if (inSnapshot || row !== undefined) {
          updates.push({ key: session.key, phase, since });
        }
      }

      if (!inSnapshot) continue;
      const counted = COUNTED_PHASES.has(phase);
      if (counted) needsYou++;
      if (phase === "done") unread++;
      views.push({
        key: session.key,
        phase,
        rank: PHASE_RANK[phase],
        counted,
        since,
        ...(owner ? { owner } : {}),
        ...(dispatch ? { dispatch } : {}),
        ...(phase === "error" && turnError !== undefined ? { error: turnError } : {}),
      });
    }

    if (updates.length) {
      this.store.transaction(() => {
        for (const update of updates) {
          this.store.run(
            `INSERT INTO cli_session_attention(session_key, workspace_id, owner_user_id, phase, phase_since, turn_by_bot, seen_at)
             VALUES(?,?,?,?,?,0,0)
             ON CONFLICT(session_key) DO UPDATE SET phase=excluded.phase, phase_since=excluded.phase_since`,
            update.key,
            this.store.workspace,
            this.store.owner,
            update.phase,
            update.since,
          );
        }
      });
    }

    views.sort((a, b) => a.rank - b.rank || b.since - a.since || a.key.localeCompare(b.key));
    return { sessions: views, needsYou, unread };
  }
}

// ---------------------------------------------------------------------------
// Input guard: Bot dispatches yield while the user is typing or just sent input

/** Automated senders excluded from human-input tracking:
 * - `bot:<botId>` (tools.ts)
 * - `supervisor` (supervisor.ts SUPERVISOR_ACTOR)
 * - `team:<runId>:...` / `team` (team.ts)
 * - `secret:<requestId>` (secrets.ts durable wakeup)
 * - `system` (hub.ts internal watch/unwatch)
 * - `bot-links` (bot-links.ts internal reads)
 * `workbench` is kept as human because it drains messages the user queued. */
export function isHumanSendActor(actor: string): boolean {
  if (!actor) return false;
  if (actor.startsWith("bot:")) return false;
  if (actor.startsWith("team:") || actor === "team") return false;
  if (actor.startsWith("secret:")) return false;
  if (actor === "supervisor" || actor === "system" || actor === "bot-links") return false;
  return true;
}

export interface CliInputGuardOptions {
  clock?: () => number;
  sleep?: (ms: number) => Promise<void>;
  draftTtlMs?: number;
  sendCooldownMs?: number;
  defaultMaxMs?: number;
  defaultStepMs?: number;
}

const defaultSleep = (ms: number): Promise<void> => new Promise((resolve) => {
  const handle = setTimeout(resolve, ms);
  handle.unref?.();
});

export class CliInputGuard {
  private readonly clock: () => number;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly draftTtlMs: number;
  private readonly sendCooldownMs: number;
  private readonly defaultMaxMs: number;
  private readonly defaultStepMs: number;
  private readonly drafts = new Map<string, number>();
  private readonly humanSends = new Map<string, number>();

  constructor(options: CliInputGuardOptions = {}) {
    this.clock = options.clock ?? now;
    this.sleep = options.sleep ?? defaultSleep;
    this.draftTtlMs = options.draftTtlMs ?? DRAFT_TTL_MS;
    this.sendCooldownMs = options.sendCooldownMs ?? HUMAN_SEND_COOLDOWN_MS;
    this.defaultMaxMs = options.defaultMaxMs ?? INPUT_GUARD_MAX_MS;
    this.defaultStepMs = options.defaultStepMs ?? INPUT_GUARD_STEP_MS;
  }

  /** Records or clears an active user draft in a session's composer. */
  draft(key: string, active: boolean): void {
    if (active) {
      this.drafts.set(key, this.clock() + this.draftTtlMs);
    } else {
      this.drafts.delete(key);
    }
  }

  /** Hub send observer hook: records recent sends by human actors (and user-queued workbench sends). */
  observeSend(actor: string, key: string): void {
    if (!isHumanSendActor(actor)) return;
    this.humanSends.set(key, this.clock());
  }

  /** Whether a Bot send into `key` should wait because the user is typing or sent recently. */
  blocked(key: string): boolean {
    const t = this.clock();
    const draftUntil = this.drafts.get(key);
    if (draftUntil !== undefined) {
      if (t < draftUntil) return true;
      this.drafts.delete(key);
    }
    const sentAt = this.humanSends.get(key);
    if (sentAt !== undefined) {
      if (t - sentAt < this.sendCooldownMs) return true;
      this.humanSends.delete(key);
    }
    return false;
  }

  /** Waits until `key` is no longer blocked, or throws the user-typing error after `maxMs`. */
  async wait(key: string, options: { maxMs?: number; stepMs?: number } = {}): Promise<void> {
    const maxMs = options.maxMs ?? this.defaultMaxMs;
    const stepMs = Math.max(1, options.stepMs ?? this.defaultStepMs);
    const deadline = this.clock() + maxMs;
    while (this.blocked(key)) {
      const remaining = deadline - this.clock();
      if (remaining <= 0) {
        throw new Error(INPUT_GUARD_TIMEOUT_MESSAGE);
      }
      await this.sleep(Math.min(stepMs, remaining));
    }
  }
}
