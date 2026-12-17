// Agent area phase 2: per-session attention phase, read tracking ("seen") and
// input guard so Bot dispatches yield while the user is typing or just sent a
// message into the same session.
import {
  CLI_LIMITS,
  type CliAttentionPhase,
  type CliAttentionView,
} from "../../../shared/cli-agents.ts";
import type { TurnDigest } from "../../../shared/cli-timeline.ts";
import { now, type CoreStore, type Row } from "../store.ts";
import type { BotLinks } from "./bot-links.ts";
import type { CliAgentHub, CliTurnEvent, ListDelta } from "./hub.ts";

export const ATTENTION_DEBOUNCE_MS = 300;
export const ATTENTION_MAX_WAIT_MS = 1_500;
/** Idle project-owned sessions older than 48h are omitted from the snapshot unless explicitly linked or watched. */
export const IDLE_OWNER_WINDOW_MS = 48 * 60 * 60_000;
export const IDLE_OWNER_MAX = 200;
export const DRAFT_TTL_MS = 20_000;
export const HUMAN_SEND_COOLDOWN_MS = 30_000;
export const INPUT_GUARD_MAX_MS = 90_000;
export const INPUT_GUARD_STEP_MS = 1_000;
export const INPUT_GUARD_TIMEOUT_MESSAGE = "用户正在这个会话里输入，请稍后再发";
export const INPUT_GUARD_ABORTED_MESSAGE = "任务已停止，已取消发送";

const SQL_IN_CHUNK = 500;
// Stop hooks and the idle fallback can trail the last transcript item. Without
// a previous turn boundary, don't borrow a reply from an old cached session.
const FIRST_TURN_TAIL_MS = 30_000;

const PHASE_RANK: Record<CliAttentionPhase, number> = {
  error: 0,
  needs_you: 10,
  decide: 11,
  asked: 15,
  done: 20,
  working: 30,
  dispatched: 31,
  reviewing: 32,
  idle: 40,
};

const COUNTED_PHASES = new Set<CliAttentionPhase>(["error", "needs_you", "decide"]);

const QUESTION_PHRASE = /(要不要|是否需要|需要你|请确认|请你确认|你希望|你想要|选哪|哪个方案|可以吗|行吗|好吗|should I|do you want|would you like|which (one|option)|let me know)/i;

/** Match only the final prose paragraph. A fenced block may contain blank
 * lines or sit directly next to prose, and can still be streaming. */
export function isCliReplyQuestion(text: string): boolean {
  const paragraph: string[] = [];
  let fence = "";
  for (const line of text.trimEnd().split(/\r\n?|\n/)) {
    const marker = /^ {0,3}(`{3,}|~{3,})/.exec(line)?.[1];
    if (fence) {
      if (marker?.startsWith(fence) && line.trim() === marker) fence = "";
    } else if (marker || !line.trim()) {
      fence = marker ?? "";
      paragraph.length = 0;
    } else {
      paragraph.push(line);
    }
  }
  if (!paragraph.length || paragraph.every(line => /^(?: {4}|\t)/.test(line))) return false;
  const tail = Array.from(paragraph.join("\n").trim().slice(-800)).slice(-400).join("");
  return /[？?]$/.test(tail) || QUESTION_PHRASE.test(tail);
}

export interface CliAttentionSnapshot {
  sessions: CliAttentionView[];
  needsYou: number;
  unread: number;
}

export interface CliAttentionOptions {
  debounceMs?: number;
  maxWaitMs?: number;
  idleOwnerWindowMs?: number;
  clock?: () => number;
}

const EMPTY_SNAPSHOT_JSON = JSON.stringify({ sessions: [], needsYou: 0, unread: 0 });

export class CliAttention {
  private readonly debounceMs: number;
  private readonly maxWaitMs: number;
  private readonly idleOwnerWindowMs: number;
  private readonly clock: () => number;
  private readonly listeners = new Set<(snapshot: CliAttentionSnapshot) => void>();
  private readonly idleSince = new Map<string, number>();
  private readonly questions = new Map<string, { previousEnd?: number; asked?: boolean }>();
  private readonly offTurnEnd: () => void;
  private readonly offQueue: () => void;
  private readonly offTranscript: () => void;
  private readonly offList: () => void;
  private readonly offRequests: () => void;
  private readonly offSummary: () => void;
  private readonly offWatch: () => void;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private firstDirtyAt: number | null = null;
  private cached: CliAttentionSnapshot | null = null;
  private dirty = true;
  private lastPublishedJson: string | null = null;
  private lastPublishedNeedsYou: number | null = null;
  private closed = false;

  constructor(
    private readonly store: CoreStore,
    private readonly hub: CliAgentHub,
    private readonly botLinks: BotLinks,
    private readonly changed: () => void,
    options: CliAttentionOptions = {},
  ) {
    this.debounceMs = options.debounceMs ?? ATTENTION_DEBOUNCE_MS;
    this.maxWaitMs = Math.max(this.debounceMs, options.maxWaitMs ?? ATTENTION_MAX_WAIT_MS);
    this.idleOwnerWindowMs = options.idleOwnerWindowMs ?? IDLE_OWNER_WINDOW_MS;
    this.clock = options.clock ?? now;
    // Drop orphaned attention rows left by sessions that were deleted while Core was down.
    this.store.run(
      "DELETE FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=? AND session_key NOT IN (SELECT key FROM cli_agent_sessions)",
      this.store.workspace,
      this.store.owner,
    );
    this.offTurnEnd = hub.onTurnEnd((event) => this.onTurnEnd(event));
    this.offQueue = hub.onQueue(() => this.schedule());
    this.offTranscript = hub.onTranscriptChange(key => {
      const cached = this.questions.get(key);
      if (cached?.asked === undefined) return;
      delete cached.asked;
      this.schedule();
    });
    this.offList = hub.onList((delta) => this.onList(delta));
    this.offRequests = hub.onRequests(() => this.schedule());
    this.offSummary = hub.onSummary(() => this.schedule());
    this.offWatch = hub.onWatchChange((key) => {
      if (this.botLinks.ownerOf(key)) this.schedule();
    });
  }

  close(): void {
    this.closed = true;
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.firstDirtyAt = null;
    this.offTurnEnd();
    this.offQueue();
    this.offTranscript();
    this.offList();
    this.offRequests();
    this.offSummary();
    this.offWatch();
    this.listeners.clear();
    this.idleSince.clear();
    this.questions.clear();
  }

  /** Called when BotLinks ownership or dispatch state changes. */
  notify(): void {
    this.schedule();
  }

  /** Current attention snapshot. */
  snapshot(): CliAttentionSnapshot {
    if (!this.cached || this.dirty) {
      const next = this.compute();
      this.cached = next;
      this.dirty = false;
      if (this.lastPublishedJson === null) {
        this.lastPublishedJson = JSON.stringify(next);
        this.lastPublishedNeedsYou = next.needsYou;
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

  /** Marks one existing session as seen at current Core time and recomputes immediately. Unknown keys are ignored. */
  seen(key: string): void {
    if (this.closed) return;
    if (!this.hub.session(key)) return;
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
    this.questions.delete(key);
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
    this.questions.clear();
    this.flush();
  }

  private onList(delta: ListDelta): void {
    if (this.closed) return;
    if (delta.removes.length) {
      this.store.transaction(() => {
        for (let offset = 0; offset < delta.removes.length; offset += SQL_IN_CHUNK) {
          const chunk = delta.removes.slice(offset, offset + SQL_IN_CHUNK);
          const placeholders = chunk.map(() => "?").join(",");
          this.store.run(
            `DELETE FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=? AND session_key IN (${placeholders})`,
            this.store.workspace,
            this.store.owner,
            ...chunk,
          );
        }
      });
      for (const key of delta.removes) {
        this.idleSince.delete(key);
        this.questions.delete(key);
      }
    }
    this.schedule();
  }

  /** Determines whether a finished turn was started by an automated actor (Bot, team, supervisor, secret wakeup). */
  private isAutomatedTurn(key: string, prevTurnEndedAt: number | null): boolean {
    // The ops table, not an in-memory note of the last send: a send the device rejected (status 'failed') must not
    // claim the next turn, and the record survives a Core restart.
    const op = this.store.get(
      `SELECT created_by, created_at FROM cli_agent_ops
       WHERE session_key=? AND op IN ('send','steer') AND status!='failed'
       ORDER BY created_at DESC, rowid DESC LIMIT 1`,
      key,
    );
    if (op && (prevTurnEndedAt === null || Number(op.created_at) >= prevTurnEndedAt)) {
      return !isHumanSendActor(String(op.created_by ?? ""));
    }
    if (this.store.get("SELECT 1 FROM cli_team_workers WHERE session_key=? LIMIT 1", key)) {
      return true;
    }
    return this.botLinks.hasRunningDispatch(key);
  }

  private onTurnEnd(event: CliTurnEvent): void {
    if (this.closed) return;
    const existing = this.store.get(
      "SELECT turn_ended_at, turn_device_ended_at FROM cli_session_attention WHERE session_key=?",
      event.key,
    );
    // Same device endedAt means a replayed turn after reconnect/restart: ignore so read turns stay read.
    if (typeof existing?.turn_device_ended_at === "number" && existing.turn_device_ended_at === event.endedAt) {
      return;
    }
    const at = this.clock();
    const prevEndedAt = typeof existing?.turn_ended_at === "number" ? existing.turn_ended_at : null;
    const byBot = this.isAutomatedTurn(event.key, prevEndedAt) ? 1 : 0;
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
    this.questions.delete(event.key);
    if (!byBot && typeof existing?.turn_device_ended_at === "number") {
      this.questions.set(event.key, { previousEnd: existing.turn_device_ended_at });
    }
    this.schedule();
  }

  private schedule(): void {
    if (this.closed) return;
    this.dirty = true;
    const t = this.clock();
    if (this.firstDirtyAt === null) this.firstDirtyAt = t;
    const remainingMax = Math.max(0, this.maxWaitMs - (t - this.firstDirtyAt));
    const delay = Math.min(this.debounceMs, remainingMax);
    if (this.timer !== null) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = null;
      this.firstDirtyAt = null;
      this.recompute();
    }, delay);
    this.timer.unref?.();
  }

  /** Cancels any pending debounce timer and recomputes/publishes right away. */
  flush(): void {
    if (this.closed) return;
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.firstDirtyAt = null;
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
    const prevNeedsYou = this.lastPublishedNeedsYou ?? 0;
    this.lastPublishedJson = digest;
    this.lastPublishedNeedsYou = next.needsYou;
    if (digest === previous) return;
    for (const listener of Array.from(this.listeners)) {
      try { listener(next); } catch { /* a broken listener must not stop the others */ }
    }
    // Only notify global /api/state (SSE + channel scans) when the badge count actually changes.
    if (next.needsYou !== prevNeedsYou) {
      this.changed();
    }
  }

  private loadRows(keys: readonly string[]): Map<string, Row> {
    const existingRows = new Map<string, Row>();
    if (!keys.length) return existingRows;
    for (let offset = 0; offset < keys.length; offset += SQL_IN_CHUNK) {
      const chunk = keys.slice(offset, offset + SQL_IN_CHUNK);
      const placeholders = chunk.map(() => "?").join(",");
      for (const row of this.store.all(
        `SELECT * FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=? AND session_key IN (${placeholders})`,
        this.store.workspace,
        this.store.owner,
        ...chunk,
      )) {
        existingRows.set(String(row.session_key), row);
      }
    }
    return existingRows;
  }

  private cachedTurnReply(key: string, row: Row, previousEnd?: number): string {
    const end = Number(row.turn_device_ended_at);
    const after = previousEnd ?? end - FIRST_TURN_TAIL_MS;
    // The ledger covers unwatched sessions and keeps the real tail of long
    // replies. Its SQL timestamps are adjusted to Core time, the digest and
    // cli.turn timestamps are both on the device clock.
    const latest = this.store.get(
      "SELECT digest_json,updated_at FROM cli_agent_turns WHERE session_key=? ORDER BY started_at DESC,rowid DESC LIMIT 1",
      key,
    );
    let fallback: TurnDigest | undefined;
    if (latest) {
      const digest = JSON.parse(this.store.decrypt(String(latest.digest_json))) as TurnDigest;
      // Some harnesses don't close a ledger turn until the next prompt.
      const matches = digest.endedAt === null
        ? digest.startedAt > (previousEnd ?? 0) && digest.startedAt <= end
          && Number(latest.updated_at) >= Number(row.turn_ended_at) - FIRST_TURN_TAIL_MS
        : digest.endedAt > after && digest.endedAt <= end;
      if (matches && digest.endedAt === end && digest.reply) return digest.reply;
      if (matches) fallback = digest;
    }
    // A newer cached reply or prompt supersedes a lagging ledger. Never
    // search through another prompt or a native turn start for a question.
    for (const item of this.hub.recentItems(key)) {
      if (item.ts > end) continue;
      if (item.ts <= after || (fallback && item.ts < fallback.startedAt)) break;
      if (fallback?.endedAt && item.ts <= fallback.endedAt && fallback.reply) return fallback.reply;
      if ((item.kind === "user" && !item.queued) || (item.kind === "turn" && item.phase === "started")) {
        if (fallback && item.ts > fallback.startedAt) return "";
        break;
      }
      if (item.kind === "assistant" && item.replyPhase !== "commentary" && item.replyPhase !== "artifact") return item.text;
    }
    return fallback?.reply ?? "";
  }

  private turnAsked(key: string, row: Row): boolean {
    const cached = this.questions.get(key) ?? {};
    if (cached.asked === undefined) {
      try {
        cached.asked = isCliReplyQuestion(this.cachedTurnReply(key, row, cached.previousEnd));
      } catch {
        // An unreadable cached transcript must not break the attention list.
        cached.asked = false;
      }
      this.questions.set(key, cached);
    }
    return cached.asked;
  }

  private compute(): CliAttentionSnapshot {
    const at = this.clock();
    const visible = this.hub.visibleSessions();
    const { owners, dispatches } = this.botLinks.attentionData(visible);
    const pendingRequests = new Set(
      this.store
        .all("SELECT DISTINCT session_key FROM cli_agent_requests WHERE status='pending'")
        .map((row) => String(row.session_key)),
    );
    for (const card of this.hub.secretRequestsProvider?.() ?? []) pendingRequests.add(card.key);

    const existingRows = this.loadRows(visible.map((session) => session.key));
    const unseenHumanKeys = new Set<string>();
    for (const [key, row] of existingRows) {
      if (typeof row.turn_ended_at === "number" && row.turn_ended_at > Number(row.seen_at) && !row.turn_by_bot) {
        unseenHumanKeys.add(key);
      }
    }
    const autoSending = this.hub.workbench?.autoSendingKeys([...unseenHumanKeys]);
    const visibleKeys = new Set<string>(visible.map((session) => session.key));
    for (const key of this.idleSince.keys()) {
      if (!visibleKeys.has(key)) this.idleSince.delete(key);
    }

    const views: CliAttentionView[] = [];
    const updates: Array<{ key: string; phase: CliAttentionPhase; since: number }> = [];
    let needsYou = 0;
    let unread = 0;
    let idleProjectOwners = 0;

    for (const session of visible) {
      const row = existingRows.get(session.key);
      const owner = owners.get(session.key);
      const dispatch = dispatches.get(session.key);
      const turnReason = typeof row?.turn_reason === "string" ? row.turn_reason : null;
      const turnError = typeof row?.turn_error === "string" && row.turn_error.length > 0 ? row.turn_error : undefined;
      const unseenHumanTurn = unseenHumanKeys.has(session.key);

      let phase: CliAttentionPhase;
      if (session.online && (session.state === "waiting" || pendingRequests.has(session.key))) {
        phase = "needs_you";
      } else if (dispatch?.status === "needs_user" && session.state !== "running") {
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
        phase = session.online && session.state !== "stopped" && autoSending?.has(session.key)
          ? "working" : "done";
      } else {
        phase = "idle";
      }

      let showIdleOwner = false;
      if (phase === "idle" && !dispatch && owner !== undefined) {
        if (owner.origin !== "project" || this.hub.isWatched(session.key)) {
          showIdleOwner = true;
        } else if (idleProjectOwners < IDLE_OWNER_MAX && session.lastActivityAt >= at - this.idleOwnerWindowMs) {
          showIdleOwner = true;
          idleProjectOwners += 1;
        }
      }
      const inSnapshot = phase !== "idle" || dispatch !== undefined || showIdleOwner;

      const prevPhase = typeof row?.phase === "string" ? row.phase : null;
      const prevSince = typeof row?.phase_since === "number" ? row.phase_since : null;
      let since: number;
      if (prevPhase === phase && prevSince !== null) {
        since = prevSince;
      } else if (phase === "idle" && row === undefined) {
        const cachedIdle = this.idleSince.get(session.key);
        if (cachedIdle !== undefined) {
          since = cachedIdle;
        } else {
          since = at;
          if (inSnapshot) this.idleSince.set(session.key, since);
        }
      } else {
        since = at;
        this.idleSince.delete(session.key);
        if (phase !== "idle" || row !== undefined) {
          updates.push({ key: session.key, phase, since });
        }
      }

      if (!inSnapshot) continue;
      // Migration 99 stores the unread lifecycle as done. A late reply may
      // refine its label and rank without resetting since or the seen token.
      const displayPhase = phase === "done" && row && this.turnAsked(session.key, row) ? "asked" : phase;
      const counted = COUNTED_PHASES.has(displayPhase);
      if (counted) needsYou++;
      if (phase === "done") unread++;
      views.push({
        key: session.key,
        phase: displayPhase,
        rank: PHASE_RANK[displayPhase],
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

  /** Waits until `key` is no longer blocked, throws if aborted, or throws the user-typing error after `maxMs`. */
  async wait(key: string, options: { maxMs?: number; stepMs?: number; shouldAbort?: () => boolean } = {}): Promise<void> {
    const maxMs = options.maxMs ?? this.defaultMaxMs;
    const stepMs = Math.max(1, options.stepMs ?? this.defaultStepMs);
    const deadline = this.clock() + maxMs;
    while (this.blocked(key)) {
      if (options.shouldAbort?.()) throw new Error(INPUT_GUARD_ABORTED_MESSAGE);
      const remaining = deadline - this.clock();
      if (remaining <= 0) {
        throw new Error(INPUT_GUARD_TIMEOUT_MESSAGE);
      }
      await this.sleep(Math.min(stepMs, remaining));
    }
    if (options.shouldAbort?.()) throw new Error(INPUT_GUARD_ABORTED_MESSAGE);
  }
}
