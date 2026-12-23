// Agent area phase 2: per-session attention phase, read tracking ("seen") and
// input guard so Bot dispatches yield while the user is typing or just sent a
// message into the same session.
import { CLI_LIMITS, } from "../../../shared/cli-agents.ts";
import { clipPreview } from "../notification-preview.ts";
import { now } from "../store.ts";
export const ATTENTION_DEBOUNCE_MS = 300;
export const ATTENTION_MAX_WAIT_MS = 1_500;
/** Unread results and failures must survive this long before interrupting a person. */
export const ATTENTION_GRACE_MS = 20_000;
/** Desktop-auto mobile pending results older than grace + this delay expire without replaying. */
export const MOBILE_PENDING_MAX_DELAY_MS = 120_000;
export const TEAM_PROGRESS_GRACE_MS = 120_000;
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
/** Exact reply tail cap in `cli-agents-node/turn-ledger.ts` (`[...text].slice(-400)`). */
const LEDGER_REPLY_LIMIT = 400;
function ledgerReply(text) {
    return { text, truncatedHead: Array.from(text).length > LEDGER_REPLY_LIMIT };
}
const PHASE_RANK = {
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
const COUNTED_PHASES = new Set(["error", "needs_you", "decide"]);
const QUESTION_PHRASE = /(要不要|是否需要|需要你|请确认|请你确认|你希望|你想要|选哪|哪个方案|可以吗|行吗|好吗|should I|do you want|would you like|which (one|option)|let me know)/i;
/** Match only the final prose paragraph. A fenced block may contain blank
 * lines or sit directly next to prose, and can still be streaming. */
export function isCliReplyQuestion(text) {
    const paragraph = [];
    let fence = "";
    for (const line of text.trimEnd().split(/\r\n?|\n/)) {
        const marker = /^ {0,3}(`{3,}|~{3,})/.exec(line)?.[1];
        if (fence) {
            if (marker?.startsWith(fence) && line.trim() === marker)
                fence = "";
        }
        else if (marker || !line.trim()) {
            fence = marker ?? "";
            paragraph.length = 0;
        }
        else {
            paragraph.push(line);
        }
    }
    if (!paragraph.length || paragraph.every(line => /^(?: {4}|\t)/.test(line)))
        return false;
    const tail = Array.from(paragraph.join("\n").trim().slice(-800)).slice(-400).join("");
    return /[？?]$/.test(tail) || QUESTION_PHRASE.test(tail);
}
const EMPTY_SNAPSHOT_JSON = JSON.stringify({ sessions: [], needsYou: 0, unread: 0 });
export class CliAttention {
    store;
    hub;
    botLinks;
    changed;
    debounceMs;
    maxWaitMs;
    clock;
    startedAt;
    listeners = new Set();
    running = new Set();
    idleSince = new Map();
    questions = new Map();
    offTurnEnd;
    offQueue;
    offTeam;
    offTranscript;
    offList;
    offRequests;
    offSummary;
    offWatch;
    timer = null;
    graceAt = null;
    firstDirtyAt = null;
    cached = null;
    dirty = true;
    lastPublishedJson = null;
    lastPublishedNeedsYou = null;
    closed = false;
    constructor(store, hub, botLinks, changed, options = {}) {
        this.store = store;
        this.hub = hub;
        this.botLinks = botLinks;
        this.changed = changed;
        this.debounceMs = options.debounceMs ?? ATTENTION_DEBOUNCE_MS;
        this.maxWaitMs = Math.max(this.debounceMs, options.maxWaitMs ?? ATTENTION_MAX_WAIT_MS);
        this.clock = options.clock ?? now;
        this.startedAt = this.clock();
        // Drop orphaned attention rows left by sessions that were deleted while Core was down.
        this.store.run("DELETE FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=? AND session_key NOT IN (SELECT key FROM cli_agent_sessions)", this.store.workspace, this.store.owner);
        // Retire pre-restart desktop-auto pending rows so a Core restart never replays stale mobile alerts.
        this.store.run(`UPDATE cli_session_attention
       SET mobile_seen_at=MAX(mobile_seen_at, seen_at)
       WHERE workspace_id=? AND owner_user_id=?
         AND turn_ended_at IS NOT NULL
         AND seen_at>=turn_ended_at
         AND mobile_seen_at<turn_ended_at`, this.store.workspace, this.store.owner);
        for (const row of this.store.all("SELECT key FROM cli_agent_sessions WHERE state='running'")) {
            this.running.add(String(row.key));
        }
        this.offTurnEnd = hub.onTurnEnd((event) => this.onTurnEnd(event));
        this.offQueue = hub.onQueue(() => this.schedule());
        this.offTeam = hub.onTeam(() => this.schedule());
        this.offTranscript = hub.onTranscriptChange(key => {
            const cached = this.questions.get(key);
            if (cached?.asked === undefined)
                return;
            delete cached.asked;
            delete cached.preview;
            this.schedule();
        });
        this.offList = hub.onList((delta) => this.onList(delta));
        this.offRequests = hub.onRequests(() => this.schedule());
        this.offSummary = hub.onSummary(() => this.schedule());
        this.offWatch = hub.onWatchChange(() => {
            if (this.graceAt !== null)
                this.schedule();
        });
    }
    close() {
        this.closed = true;
        if (this.timer !== null) {
            clearTimeout(this.timer);
            this.timer = null;
        }
        this.firstDirtyAt = null;
        this.graceAt = null;
        this.offTurnEnd();
        this.offQueue();
        this.offTeam();
        this.offTranscript();
        this.offList();
        this.offRequests();
        this.offSummary();
        this.offWatch();
        this.listeners.clear();
        this.running.clear();
        this.idleSince.clear();
        this.questions.clear();
    }
    /** Called when BotLinks dispatch state changes. */
    notify() {
        this.schedule();
    }
    /** Current attention snapshot. */
    snapshot() {
        // A read can race the timer (or an injected clock can advance independently).
        if (this.graceAt !== null && this.clock() >= this.graceAt)
            this.flush();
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
    counts() {
        const current = this.snapshot();
        return { needsYou: current.needsYou, unread: current.unread };
    }
    /** Subscribe to snapshot changes. */
    onChange(listener) {
        this.listeners.add(listener);
        return () => { this.listeners.delete(listener); };
    }
    /** Whether desktop auto-seen may leave `mobile_seen_at` behind so a real main session's
     * completion or error still reaches mobile after the 20s grace unless mobile views it. */
    canPreserveMobilePending(key, row, at) {
        if (typeof row.turn_ended_at !== "number")
            return false;
        if (row.turn_ended_at <= Number(row.mobile_seen_at ?? 0))
            return false;
        if (at >= row.turn_ended_at + ATTENTION_GRACE_MS)
            return false;
        if (row.turn_by_bot)
            return false;
        const session = this.hub.session(key);
        if (!session || session.hidden || session.archived || session.state === "running")
            return false;
        if (typeof this.hub.mobileRoots === "function" && !this.hub.mobileRoots([session.key]).has(session.key))
            return false;
        const { dispatches } = this.botLinks.attentionData();
        if (dispatches.has(key))
            return false;
        const { visible: pendingRequests, held } = this.hub.pendingRequestKeys();
        if (session.online && (pendingRequests.has(key) || (session.state === "waiting" && !held.has(key))))
            return false;
        const route = this.turnRouting([key]).get(key);
        if (typeof route?.worker_lead === "string" || typeof route?.dispatch_status === "string")
            return false;
        if (!this.hub.automationPaused() && route?.supervised === 1)
            return false;
        if (session.online && session.state !== "stopped" && this.hub.workbench?.autoSendingKeys([key]).has(key))
            return false;
        const turnReason = typeof row.turn_reason === "string" ? row.turn_reason : null;
        // `.asked` surfaces immediately with no 20s grace (already notified), whereas `done` and `error`
        // are still inside the 20s grace window and must still reach mobile unless mobile views them.
        if (turnReason !== "error" && this.turnAsked(key, row))
            return false;
        return true;
    }
    /** Marks one existing session as seen at current Core time and recomputes immediately. Unknown keys are ignored. */
    seen(key, source = "explicit") {
        if (this.closed)
            return;
        if (!this.hub.session(key))
            return;
        const at = this.clock();
        if (source === "desktop-auto") {
            const existing = this.store.get("SELECT * FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=? AND session_key=?", this.store.workspace, this.store.owner, key);
            if (existing && this.canPreserveMobilePending(key, existing, at)) {
                // Desktop focus auto-seen during the 20s grace clears desktop unread/error without
                // suppressing mobile's alert for a real main session unless mobile views it or an explicit read occurs.
                this.store.run(`UPDATE cli_session_attention
           SET seen_at=MAX(seen_at, ?)
           WHERE workspace_id=? AND owner_user_id=? AND session_key=?`, at, this.store.workspace, this.store.owner, key);
                this.flush();
                return;
            }
        }
        this.store.run(`INSERT INTO cli_session_attention(session_key, workspace_id, owner_user_id, turn_by_bot, seen_at, mobile_seen_at)
       VALUES(?,?,?,0,?,?)
       ON CONFLICT(session_key) DO UPDATE SET
         seen_at=MAX(cli_session_attention.seen_at, excluded.seen_at),
         mobile_seen_at=MAX(cli_session_attention.mobile_seen_at, excluded.mobile_seen_at)`, key, this.store.workspace, this.store.owner, at, at);
        this.questions.delete(key);
        this.flush();
    }
    /** Marks all tracked sessions in this workspace as seen at current Core time and recomputes immediately. */
    seenAll() {
        if (this.closed)
            return;
        const at = this.clock();
        this.store.run("UPDATE cli_session_attention SET seen_at=MAX(seen_at, ?), mobile_seen_at=MAX(mobile_seen_at, ?) WHERE workspace_id=? AND owner_user_id=?", at, at, this.store.workspace, this.store.owner);
        this.questions.clear();
        this.flush();
    }
    onList(delta) {
        if (this.closed)
            return;
        // Consume an old result on the actual transition, even if another idle
        // update arrives within the same debounce. A turn can end before discovery
        // stops reporting "running", so repeated running upserts do not qualify.
        const resumed = [];
        const hiddenOrArchived = [];
        for (const { key, state, hidden, archived } of delta.upserts) {
            if (state !== "running") {
                this.running.delete(key);
            }
            else if (!this.running.has(key)) {
                this.running.add(key);
                this.questions.delete(key);
                resumed.push(key);
            }
            if (hidden || archived)
                hiddenOrArchived.push(key);
        }
        if (resumed.length) {
            this.store.run(`UPDATE cli_session_attention
         SET seen_at=MAX(seen_at, turn_ended_at),
             mobile_seen_at=MAX(mobile_seen_at, turn_ended_at)
         WHERE workspace_id=? AND owner_user_id=?
           AND (turn_ended_at>seen_at OR turn_ended_at>mobile_seen_at)
           AND session_key IN (SELECT value FROM json_each(?))`, this.store.workspace, this.store.owner, JSON.stringify(resumed));
        }
        if (hiddenOrArchived.length) {
            this.store.run(`UPDATE cli_session_attention
         SET mobile_seen_at=MAX(mobile_seen_at, turn_ended_at)
         WHERE workspace_id=? AND owner_user_id=?
           AND turn_ended_at IS NOT NULL
           AND seen_at>=turn_ended_at
           AND turn_ended_at>mobile_seen_at
           AND session_key IN (SELECT value FROM json_each(?))`, this.store.workspace, this.store.owner, JSON.stringify(hiddenOrArchived));
        }
        if (delta.removes.length) {
            this.store.transaction(() => {
                for (let offset = 0; offset < delta.removes.length; offset += SQL_IN_CHUNK) {
                    const chunk = delta.removes.slice(offset, offset + SQL_IN_CHUNK);
                    const placeholders = chunk.map(() => "?").join(",");
                    this.store.run(`DELETE FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=? AND session_key IN (${placeholders})`, this.store.workspace, this.store.owner, ...chunk);
                }
            });
            for (const key of delta.removes) {
                this.running.delete(key);
                this.idleSince.delete(key);
                this.questions.delete(key);
            }
        }
        this.schedule();
    }
    /** Determines whether a finished turn was started by an automated actor (Bot, team, supervisor, secret wakeup). */
    isAutomatedTurn(key, prevTurnEndedAt) {
        // The ops table, not an in-memory note of the last send: a send the device rejected (status 'failed') must not
        // claim the next turn, and the record survives a Core restart.
        const op = this.store.get(`SELECT created_by, created_at FROM cli_agent_ops
       WHERE session_key=? AND op IN ('send','steer') AND status!='failed'
       ORDER BY created_at DESC, rowid DESC LIMIT 1`, key);
        if (op && (prevTurnEndedAt === null || Number(op.created_at) >= prevTurnEndedAt)) {
            const actor = String(op.created_by ?? "");
            const lead = /^team:(.+):lead$/.exec(actor);
            if (lead && this.store.get(`SELECT 1 FROM cli_team_runs WHERE id=? AND lead_key=?
         AND (status='active' OR (status='finished' AND COALESCE(finished_at,updated_at)>=?))`, lead[1], key, op.created_at))
                return false;
            return !isHumanSendActor(actor);
        }
        if (this.store.get("SELECT 1 FROM cli_team_workers WHERE session_key=? LIMIT 1", key)) {
            return true;
        }
        return this.botLinks.hasRunningDispatch(key);
    }
    onTurnEnd(event) {
        if (this.closed)
            return;
        const existing = this.store.get("SELECT turn_ended_at, turn_device_ended_at FROM cli_session_attention WHERE session_key=?", event.key);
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
        this.store.run(`INSERT INTO cli_session_attention(
         session_key, workspace_id, owner_user_id,
         turn_ended_at, turn_device_ended_at, turn_reason, turn_error, turn_by_bot, seen_at
       ) VALUES(?,?,?,?,?,?,?,?,0)
       ON CONFLICT(session_key) DO UPDATE SET
         turn_ended_at=excluded.turn_ended_at,
         turn_device_ended_at=excluded.turn_device_ended_at,
         turn_reason=excluded.turn_reason,
         turn_error=excluded.turn_error,
         turn_by_bot=excluded.turn_by_bot`, event.key, this.store.workspace, this.store.owner, at, event.endedAt, event.reason, turnError, byBot);
        this.questions.delete(event.key);
        if (typeof existing?.turn_device_ended_at === "number") {
            this.questions.set(event.key, { previousEnd: existing.turn_device_ended_at });
        }
        this.schedule();
    }
    schedule() {
        if (this.closed)
            return;
        this.dirty = true;
        this.firstDirtyAt ??= this.clock();
        this.armTimer();
    }
    /** One timer for the snapshot. Busy sessions cannot postpone a quiet
     * session's deadline, and expiry needs no further device event. */
    armTimer() {
        if (this.timer !== null)
            clearTimeout(this.timer);
        this.timer = null;
        if (this.closed || (this.firstDirtyAt === null && this.graceAt === null))
            return;
        const at = this.clock();
        const debounceAt = this.firstDirtyAt === null ? Infinity
            : Math.min(at + this.debounceMs, this.firstDirtyAt + this.maxWaitMs);
        const due = Math.min(debounceAt, this.graceAt ?? Infinity);
        this.timer = setTimeout(() => {
            this.timer = null;
            this.firstDirtyAt = null;
            this.recompute();
        }, Math.max(0, due - at));
        this.timer.unref?.();
    }
    /** Cancels any pending debounce timer and recomputes/publishes right away. */
    flush() {
        if (this.closed)
            return;
        if (this.timer !== null) {
            clearTimeout(this.timer);
            this.timer = null;
        }
        this.firstDirtyAt = null;
        this.dirty = true;
        this.recompute();
    }
    recompute() {
        if (this.closed)
            return;
        const next = this.compute();
        this.cached = next;
        this.dirty = false;
        const digest = JSON.stringify(next);
        const previous = this.lastPublishedJson ?? EMPTY_SNAPSHOT_JSON;
        const prevNeedsYou = this.lastPublishedNeedsYou ?? 0;
        this.lastPublishedJson = digest;
        this.lastPublishedNeedsYou = next.needsYou;
        if (digest === previous)
            return;
        for (const listener of Array.from(this.listeners)) {
            try {
                listener(next);
            }
            catch { /* a broken listener must not stop the others */ }
        }
        // Only notify global /api/state (SSE + channel scans) when the badge count actually changes.
        if (next.needsYou !== prevNeedsYou) {
            this.changed();
        }
    }
    loadRows(keys) {
        const existingRows = new Map();
        if (!keys.length)
            return existingRows;
        for (let offset = 0; offset < keys.length; offset += SQL_IN_CHUNK) {
            const chunk = keys.slice(offset, offset + SQL_IN_CHUNK);
            const placeholders = chunk.map(() => "?").join(",");
            for (const row of this.store.all(`SELECT * FROM cli_session_attention WHERE workspace_id=? AND owner_user_id=? AND session_key IN (${placeholders})`, this.store.workspace, this.store.owner, ...chunk)) {
                existingRows.set(String(row.session_key), row);
            }
        }
        return existingRows;
    }
    failedQueueBySession(keys) {
        const failed = new Map();
        if (!keys.length)
            return failed;
        for (let offset = 0; offset < keys.length; offset += SQL_IN_CHUNK) {
            const chunk = keys.slice(offset, offset + SQL_IN_CHUNK);
            const placeholders = chunk.map(() => "?").join(",");
            for (const row of this.store.all(`SELECT w.session_key, MAX(o.updated_at) AS failed_at
           FROM cli_agent_outbox o
           JOIN cli_agent_workbench w ON w.id=o.workbench_id
          WHERE o.status='failed' AND o.seq<>0
            AND w.deleted_at IS NULL
            AND w.session_key IN (${placeholders})
          GROUP BY w.session_key`, ...chunk)) {
                const key = String(row.session_key);
                const failedAt = Number(row.failed_at);
                if (key && Number.isFinite(failedAt))
                    failed.set(key, failedAt);
            }
        }
        return failed;
    }
    /** Only unread turns need routing. Keep historical worker identity separate
     * from a live lead, and never let a retry for an older turn hide a new error. */
    turnRouting(keys) {
        const result = new Map();
        if (!keys.length)
            return result;
        for (const row of this.store.all(`SELECT a.session_key,
         CASE WHEN a.turn_reason='error' THEN EXISTS (
           SELECT 1 FROM cli_team_runs r WHERE r.lead_key=a.session_key AND r.status='finished'
             AND r.created_at<=a.turn_ended_at AND COALESCE(r.finished_at,r.updated_at)>=(SELECT MAX(o.created_at) FROM cli_agent_ops o
               WHERE o.session_key=a.session_key AND o.op IN ('send','steer') AND o.status!='failed'
                 AND o.created_at<=a.turn_ended_at)
         ) END AS finished_lead,
         (SELECT CASE WHEN r.status='active' THEN r.lead_key ELSE '' END
            FROM cli_team_workers w JOIN cli_team_runs r ON r.id=w.run_id
           WHERE w.session_key=a.session_key
           ORDER BY (r.status IN ('active','paused')) DESC,w.created_at DESC LIMIT 1) AS worker_lead,
         (SELECT d.status FROM bot_cli_dispatches d JOIN bots b ON b.id=d.bot_id
           WHERE d.session_key=a.session_key AND b.workspace_id=a.workspace_id AND b.owner_user_id=a.owner_user_id
             AND d.created_at<=a.turn_ended_at AND d.updated_at>=a.turn_ended_at
           ORDER BY d.created_at DESC,d.rowid DESC LIMIT 1) AS dispatch_status,
         EXISTS (SELECT 1 FROM cli_agent_supervision_actions s WHERE s.session_key=a.session_key
                  AND s.ended_at=a.turn_device_ended_at AND s.status IN ('pending','sent')) AS supervised
       FROM cli_session_attention a WHERE a.workspace_id=? AND a.owner_user_id=?
         AND a.session_key IN (SELECT value FROM json_each(?))`, this.store.workspace, this.store.owner, JSON.stringify(keys)))
            result.set(String(row.session_key), row);
        return result;
    }
    cachedTurnReply(key, row, previousEnd) {
        const end = Number(row.turn_device_ended_at);
        const after = previousEnd ?? end - FIRST_TURN_TAIL_MS;
        // The ledger covers unwatched sessions and keeps the real tail of long
        // replies. Its SQL timestamps are adjusted to Core time, the digest and
        // cli.turn timestamps are both on the device clock.
        const latest = this.store.get("SELECT digest_json,updated_at FROM cli_agent_turns WHERE session_key=? ORDER BY started_at DESC,rowid DESC LIMIT 1", key);
        let fallback;
        let exactLedgerReply;
        if (latest) {
            const digest = JSON.parse(this.store.decrypt(String(latest.digest_json)));
            // Some harnesses don't close a ledger turn until the next prompt.
            const matches = digest.endedAt === null
                ? digest.startedAt > (previousEnd ?? 0) && digest.startedAt <= end
                    && Number(latest.updated_at) >= Number(row.turn_ended_at) - FIRST_TURN_TAIL_MS
                : digest.endedAt > after && digest.endedAt <= end;
            if (matches && digest.endedAt === end && digest.reply)
                exactLedgerReply = digest.reply;
            if (matches)
                fallback = digest;
        }
        // Prefer the full untruncated assistant reply when cached in recentItems and consistent
        // with the closed ledger tail (avoiding `slice(-400)` mid-sentence truncation).
        for (const item of this.hub.recentItems(key)) {
            if (item.ts > end)
                continue;
            if (item.ts <= after || (fallback && item.ts < fallback.startedAt))
                break;
            if (!exactLedgerReply && fallback?.endedAt && item.ts <= fallback.endedAt && fallback.reply) {
                return ledgerReply(fallback.reply);
            }
            if ((item.kind === "user" && !item.queued) || (item.kind === "turn" && item.phase === "started")) {
                if (exactLedgerReply)
                    return ledgerReply(exactLedgerReply);
                if (fallback && item.ts > fallback.startedAt)
                    return { text: "", truncatedHead: false };
                break;
            }
            if (item.kind === "assistant" && item.replyPhase !== "commentary" && item.replyPhase !== "artifact") {
                if (!exactLedgerReply)
                    return { text: item.text, truncatedHead: false };
                if (item.text.length >= exactLedgerReply.length && item.text.trimEnd().endsWith(exactLedgerReply.trimEnd())) {
                    return { text: item.text, truncatedHead: false };
                }
                return ledgerReply(exactLedgerReply);
            }
        }
        return ledgerReply(exactLedgerReply ?? fallback?.reply ?? "");
    }
    turnAsked(key, row) {
        const cached = this.questions.get(key) ?? {};
        if (cached.asked === undefined) {
            try {
                const { text: reply, truncatedHead } = this.cachedTurnReply(key, row, cached.previousEnd);
                cached.asked = isCliReplyQuestion(reply);
                cached.preview = this.hub.notificationText?.(reply, cached.asked, {
                    truncatedHead,
                    skipHollow: !cached.asked,
                });
            }
            catch {
                // An unreadable cached transcript must not break the attention list.
                cached.asked = false;
            }
            this.questions.set(key, cached);
        }
        return cached.asked;
    }
    teamAttention(visible, rows, pending, at) {
        const sessions = new Map(visible.map(s => [s.key, s]));
        const leads = new Map();
        const forwarded = new Set();
        const cards = pending.size ? this.hub.requestsByKey() : undefined;
        let deadline = Infinity;
        // A run may release held approvals while pausing or finishing. Keep those
        // workers routable even though only active runs can defer a result.
        const workers = this.store.all(`WITH runs AS (
         SELECT r.id,r.lead_key,r.status,
           EXISTS (SELECT 1 FROM cli_team_mail m WHERE m.run_id=r.id AND m.recipient='lead'
             AND m.status IN ('pending','queued') AND m.hold_reason IS NOT 'pull') AS mail
         FROM cli_team_runs r WHERE r.status='active' OR r.id IN (
           SELECT run_id FROM cli_team_workers WHERE session_key IN (SELECT value FROM json_each(?)))
       )
       SELECT r.lead_key,r.status AS run_status,r.mail,w.id,w.name,w.session_key,w.device_id,w.status,
         d.status AS dispatch,d.updated_at AS changed_at,
         (SELECT MAX(t.updated_at) FROM cli_team_tasks t WHERE t.run_id=r.id AND t.worker_id=w.id
           AND t.status='ready' AND NOT EXISTS (
             SELECT 1 FROM cli_team_settings WHERE id=1 AND json_valid(settings_json) AND
               (json_extract(settings_json,'$.dispatchMode')='off' OR
                (json_type(settings_json,'$.enabledEngines')='array' AND w.engine NOT IN
                  (SELECT value FROM json_each(settings_json,'$.enabledEngines')))))
           AND NOT EXISTS (SELECT 1 FROM cli_team_dispatches x
             WHERE x.task_id=t.id AND x.status IN ('starting','running','unknown'))) AS ready_at
       FROM runs r LEFT JOIN cli_team_workers w ON w.run_id=r.id
       LEFT JOIN cli_team_dispatches d ON d.id=(
         SELECT id FROM cli_team_dispatches WHERE worker_id=w.id
         ORDER BY created_at DESC,rowid DESC LIMIT 1)
       ORDER BY (r.status='active') DESC,w.created_at DESC`, JSON.stringify([...pending]));
        for (const w of workers) {
            const lead = sessions.get(String(w.lead_key));
            if (!lead)
                continue;
            let team = leads.get(lead.key);
            if (!team) {
                team = { active: false, working: false, workers: 0, completed: 0, cards: [] };
                leads.set(lead.key, team);
            }
            const worker = sessions.get(String(w.session_key));
            if (worker?.online && pending.has(worker.key) && !forwarded.has(worker.key)) {
                for (const card of cards?.get(worker.key) ?? []) {
                    if (card.expiresAt <= at)
                        continue;
                    const name = this.hub.notificationText?.(String(w.name));
                    const prefix = name ? `工人 ${name}：` : "工人：";
                    team.cards.push({ id: card.id, preview: clipPreview(prefix + (card.mobilePreview || "需要你确认一下"), 140) });
                    forwarded.add(worker.key);
                }
            }
            if (w.run_status !== "active")
                continue;
            team.active = true;
            if (w.id)
                team.workers++;
            if (w.dispatch === "reported")
                team.completed++;
            if (!lead.online || lead.state === "stopped")
                continue;
            if (w.mail)
                team.working = true;
            let until = 0;
            if (w.dispatch === "starting" || w.dispatch === "running") {
                if (worker?.online && (worker.state === "running" || worker.state === "waiting"))
                    team.working = true;
                // cli.turn may precede the idle list delta and the silent-worker nudge.
                until = Math.max(Number(w.changed_at), Number(rows.get(String(w.session_key))?.turn_ended_at ?? 0), worker && worker.lastActivityAt <= at ? worker.lastActivityAt : 0) + TEAM_PROGRESS_GRACE_MS;
            }
            else if (w.ready_at && w.status === "starting" && !this.hub.automationPaused()
                && this.hub.isDeviceOnline(String(w.device_id))) {
                until = Number(w.ready_at) + TEAM_PROGRESS_GRACE_MS;
            }
            if (until > at) {
                deadline = Math.min(deadline, until);
                team.working = true;
            }
        }
        return { leads, forwarded, deadline, cards };
    }
    compute() {
        const at = this.clock();
        // Keep child sessions in the attention input. Ordinary worker results are
        // filtered by `child` below, while worker failures and questions still
        // need to reach the lead inbox.
        const visible = this.hub.directoryVisibleSessions(true);
        const { dispatches } = this.botLinks.attentionData();
        const { visible: pendingRequests, held } = this.hub.pendingRequestKeys();
        const visibleKeysList = visible.map((session) => session.key);
        const existingRows = this.loadRows(visibleKeysList);
        const failedQueue = this.failedQueueBySession(visibleKeysList);
        const desktopUnseenKeys = new Set();
        const mobileOnlyKeys = [];
        for (const [key, row] of existingRows) {
            if (typeof row.turn_ended_at !== "number")
                continue;
            if (row.turn_ended_at > Number(row.seen_at)) {
                desktopUnseenKeys.add(key);
            }
            else if (row.turn_ended_at > Number(row.mobile_seen_at ?? 0)) {
                mobileOnlyKeys.push(key);
            }
        }
        const routingKeys = [...desktopUnseenKeys, ...mobileOnlyKeys];
        const routing = this.turnRouting(routingKeys);
        const autoSending = this.hub.workbench?.autoSendingKeys(routingKeys);
        const mobileOnlyRoots = mobileOnlyKeys.length && typeof this.hub.mobileRoots === "function"
            ? this.hub.mobileRoots(mobileOnlyKeys)
            : new Set(mobileOnlyKeys);
        const runningLeads = new Set(visible
            .filter(s => s.online && s.state === "running" && !pendingRequests.has(s.key))
            .map(s => s.key));
        const paused = this.hub.automationPaused();
        const visibleKeys = new Set(visible.map((session) => session.key));
        for (const key of this.idleSince.keys()) {
            if (!visibleKeys.has(key))
                this.idleSince.delete(key);
        }
        const views = [];
        const mobileCompletions = [];
        const mobileConsumed = [];
        const updates = [];
        let needsYou = 0;
        let unread = 0;
        const { leads, forwarded, deadline, cards } = this.teamAttention(visible, existingRows, pendingRequests, at);
        let nextGraceAt = Number.isFinite(deadline) ? deadline : null;
        for (const session of visible) {
            const row = existingRows.get(session.key);
            const dispatch = dispatches.get(session.key);
            const turnReason = typeof row?.turn_reason === "string" ? row.turn_reason : null;
            const turnError = typeof row?.turn_error === "string" && row.turn_error.length > 0 ? row.turn_error : undefined;
            const route = desktopUnseenKeys.has(session.key) ? routing.get(session.key) : undefined;
            const mobileRoute = route === undefined ? routing.get(session.key) : undefined;
            // Workers can still fail or ask for help even when launched automatically.
            const child = typeof route?.worker_lead === "string"
                || dispatch !== undefined || typeof route?.dispatch_status === "string";
            const hasResult = route !== undefined && (!row?.turn_by_bot || child);
            const handling = route?.dispatch_status === "accepted"
                || (!paused && (route?.supervised === 1
                    || (typeof route?.worker_lead === "string" && runningLeads.has(route.worker_lead))));
            const draining = session.online && session.state !== "stopped" && autoSending?.has(session.key);
            const asked = hasResult && row && turnReason !== "error" && !draining && session.state !== "running"
                && this.turnAsked(session.key, row);
            const failedQueueAt = failedQueue.get(session.key);
            const queueFailed = failedQueueAt !== undefined && session.state !== "running";
            const team = leads.get(session.key);
            const leadError = (team?.active || route?.finished_lead === 1) && hasResult && !child
                && !handling && turnReason === "error" && session.state !== "running";
            let phase;
            if (session.online && (pendingRequests.has(session.key) || (session.state === "waiting" && !held.has(session.key)))) {
                phase = "needs_you";
            }
            else if (dispatch?.status === "needs_user" && session.state !== "running") {
                phase = "decide";
            }
            else if (queueFailed) {
                phase = "error";
            }
            else if (asked) {
                // Migration 99 stores asked as done. The question is actionable even
                // when the worker's ordinary result would go only to its coordinator.
                phase = "done";
            }
            else if (leadError) {
                phase = "error";
            }
            else if (team?.cards.length) {
                phase = "needs_you";
            }
            else if (dispatch?.status === "running") {
                phase = "dispatched";
            }
            else if (session.state === "running") {
                phase = "working";
            }
            else if (dispatch?.status === "reviewing") {
                phase = "reviewing";
            }
            else if (team?.working || (hasResult && draining)) {
                phase = "working";
            }
            else if (hasResult && turnReason === "error" && !handling) {
                phase = "error";
            }
            else if (hasResult && !child && !handling && turnReason !== "error") {
                phase = "done";
            }
            else {
                phase = "idle";
            }
            const isQueueFailedError = queueFailed && phase === "error";
            let displayPhase = phase === "done" && asked ? "asked" : phase;
            let pendingResult = false;
            if ((displayPhase === "done" || displayPhase === "error") && !isQueueFailedError && !leadError) {
                const due = Number(row?.turn_ended_at) + ATTENTION_GRACE_MS;
                if (at < due) {
                    nextGraceAt = Math.min(nextGraceAt ?? due, due);
                    displayPhase = "idle";
                    // A subscription alone doesn't prove the user saw it. Only a
                    // focused pane should acknowledge the result during the grace period.
                    pendingResult = true;
                }
            }
            let mobilePendingResult = false;
            if (mobileRoute !== undefined && row && typeof row.turn_ended_at === "number"
                && !(team?.working && phase === "working" && session.state !== "running")) {
                const endedAt = row.turn_ended_at;
                const mobileChild = typeof mobileRoute.worker_lead === "string"
                    || dispatch !== undefined || typeof mobileRoute.dispatch_status === "string";
                const mobileHandling = mobileRoute.dispatch_status === "accepted"
                    || (!paused && (mobileRoute.supervised === 1
                        || (typeof mobileRoute.worker_lead === "string" && runningLeads.has(mobileRoute.worker_lead))));
                const mobileDraining = session.online && session.state !== "stopped" && autoSending?.has(session.key);
                const mobileIsError = turnReason === "error";
                const mobileEligible = phase === "idle"
                    && !session.hidden && !session.archived
                    && mobileOnlyRoots.has(session.key)
                    && !row.turn_by_bot && !mobileChild && !mobileHandling && !mobileDraining
                    && session.state !== "running"
                    && (mobileIsError || !this.turnAsked(session.key, row));
                if (!mobileEligible) {
                    // Never leave an ineligible session with `mobile_seen_at` lagging behind `turn_ended_at`.
                    mobileConsumed.push({ key: session.key, since: endedAt });
                }
                else {
                    const due = endedAt + ATTENTION_GRACE_MS;
                    if (at < due) {
                        nextGraceAt = Math.min(nextGraceAt ?? due, due);
                        mobilePendingResult = true;
                    }
                    else {
                        if (at <= due + MOBILE_PENDING_MAX_DELAY_MS) {
                            mobileCompletions.push({
                                key: session.key,
                                phase: mobileIsError ? "error" : "done",
                                rank: mobileIsError ? PHASE_RANK.error : PHASE_RANK.done,
                                counted: mobileIsError,
                                since: endedAt,
                                ...(mobileIsError && turnError !== undefined ? { error: turnError } : {}),
                            });
                        }
                        mobileConsumed.push({ key: session.key, since: endedAt });
                    }
                }
            }
            const inSnapshot = displayPhase !== "idle" || dispatch !== undefined
                || ((pendingResult || mobilePendingResult) && this.hub.isWatched(session.key));
            const prevPhase = typeof row?.phase === "string" ? row.phase : null;
            const prevSince = typeof row?.phase_since === "number" ? row.phase_since : null;
            let since;
            if (isQueueFailedError) {
                since = failedQueueAt;
                if (prevPhase !== phase || prevSince !== since)
                    updates.push({ key: session.key, phase, since });
                this.idleSince.delete(session.key);
            }
            else if (phase === "done" || phase === "error") {
                // A second turn can finish with the same phase before the timer fires.
                since = Number(row?.turn_ended_at);
                if (prevPhase !== phase || prevSince !== since)
                    updates.push({ key: session.key, phase, since });
                this.idleSince.delete(session.key);
            }
            else if (prevPhase === phase && prevSince !== null) {
                since = prevSince;
            }
            else if (phase === "idle" && row === undefined) {
                const cachedIdle = this.idleSince.get(session.key);
                if (cachedIdle !== undefined) {
                    since = cachedIdle;
                }
                else {
                    since = at;
                    if (inSnapshot)
                        this.idleSince.set(session.key, since);
                }
            }
            else {
                since = at;
                this.idleSince.delete(session.key);
                if (phase !== "idle" || row !== undefined) {
                    updates.push({ key: session.key, phase, since });
                }
            }
            if (!inSnapshot)
                continue;
            const counted = (COUNTED_PHASES.has(displayPhase) || Boolean(team?.cards.length)) && !forwarded.has(session.key);
            if (counted)
                needsYou++;
            if (displayPhase === "done" || displayPhase === "asked")
                unread++;
            const viewSince = mobilePendingResult && typeof row?.turn_ended_at === "number"
                ? Number(row.turn_ended_at)
                : since;
            const errorText = isQueueFailedError ? "消息发送失败" : turnError;
            views.push({
                key: session.key,
                phase: displayPhase,
                rank: PHASE_RANK[displayPhase],
                counted,
                since: viewSince,
                ...(dispatch ? { dispatch } : {}),
                ...(pendingResult ? { pendingResult: true } : {}),
                ...(mobilePendingResult ? { mobilePendingResult: true } : {}),
                ...(displayPhase === "error" && errorText !== undefined ? { error: errorText } : {}),
            });
        }
        const clean = this.hub.notificationText;
        if (clean && (views.length || mobileCompletions.length)) {
            const viewCandidates = views.filter(v => !v.dispatch && v.phase !== "idle");
            const allCandidates = [...viewCandidates, ...mobileCompletions];
            if (allCandidates.length) {
                const roots = this.hub.mobileRoots(allCandidates.map(v => v.key));
                const rootKeys = [...new Set(allCandidates.filter(v => roots.has(v.key)).map(v => v.key))];
                const titles = this.hub.mobileTitles(rootKeys, new Map(visible.map(s => [s.key, s.title])));
                const subtitles = typeof this.hub.mobileSubtitles === "function"
                    ? this.hub.mobileSubtitles(rootKeys, new Map(visible.map(s => [s.key, s.deviceId])))
                    : new Map();
                for (const view of allCandidates) {
                    if (!roots.has(view.key))
                        continue;
                    view.mobileTitle = titles.get(view.key) ?? "Agent 会话";
                    const subtitle = subtitles.get(view.key);
                    if (subtitle)
                        view.mobileSubtitle = subtitle;
                    const team = leads.get(view.key);
                    if (team?.cards.length)
                        view.workerCards = team.cards;
                    // A pre-restart result may only surface after the worker timeout or read grace.
                    if (view.since < this.startedAt && ["done", "error", "asked"].includes(view.phase))
                        view.mobileSilent = true;
                    if (view.phase === "working" && team?.active && team.workers)
                        view.mobileTeam = { total: team.workers, done: team.completed };
                    const detail = view.phase === "error" ? clean(view.error ?? "")
                        : view.phase === "needs_you" ? team?.cards[0]?.preview ?? cards?.get(view.key)?.[0]?.mobilePreview
                            : view.phase === "done" || view.phase === "asked" ? this.questions.get(view.key)?.preview : undefined;
                    if (detail)
                        view.mobilePreview = detail;
                }
            }
        }
        if (updates.length || mobileConsumed.length) {
            this.store.transaction(() => {
                for (const update of updates) {
                    this.store.run(`INSERT INTO cli_session_attention(session_key, workspace_id, owner_user_id, phase, phase_since, turn_by_bot, seen_at)
             VALUES(?,?,?,?,?,0,0)
             ON CONFLICT(session_key) DO UPDATE SET phase=excluded.phase, phase_since=excluded.phase_since`, update.key, this.store.workspace, this.store.owner, update.phase, update.since);
                }
                for (const item of mobileConsumed) {
                    this.store.run(`UPDATE cli_session_attention
             SET mobile_seen_at=MAX(mobile_seen_at, ?)
             WHERE workspace_id=? AND owner_user_id=? AND session_key=?`, item.since, this.store.workspace, this.store.owner, item.key);
                }
            });
            for (const item of mobileConsumed)
                this.questions.delete(item.key);
        }
        this.graceAt = nextGraceAt;
        this.armTimer();
        views.sort((a, b) => a.rank - b.rank || b.since - a.since || a.key.localeCompare(b.key));
        mobileCompletions.sort((a, b) => a.rank - b.rank || b.since - a.since || a.key.localeCompare(b.key));
        return {
            sessions: views,
            needsYou,
            unread,
            ...(mobileCompletions.length ? { mobileCompletions } : {}),
        };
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
export function isHumanSendActor(actor) {
    if (!actor)
        return false;
    if (actor.startsWith("bot:"))
        return false;
    if (actor.startsWith("team:") || actor === "team")
        return false;
    if (actor.startsWith("secret:"))
        return false;
    if (actor === "supervisor" || actor === "system" || actor === "bot-links")
        return false;
    return true;
}
const defaultSleep = (ms) => new Promise((resolve) => {
    const handle = setTimeout(resolve, ms);
    handle.unref?.();
});
export class CliInputGuard {
    clock;
    sleep;
    draftTtlMs;
    sendCooldownMs;
    defaultMaxMs;
    defaultStepMs;
    drafts = new Map();
    humanSends = new Map();
    constructor(options = {}) {
        this.clock = options.clock ?? now;
        this.sleep = options.sleep ?? defaultSleep;
        this.draftTtlMs = options.draftTtlMs ?? DRAFT_TTL_MS;
        this.sendCooldownMs = options.sendCooldownMs ?? HUMAN_SEND_COOLDOWN_MS;
        this.defaultMaxMs = options.defaultMaxMs ?? INPUT_GUARD_MAX_MS;
        this.defaultStepMs = options.defaultStepMs ?? INPUT_GUARD_STEP_MS;
    }
    /** Records or clears an active user draft in a session's composer. */
    draft(key, active) {
        if (active) {
            this.drafts.set(key, this.clock() + this.draftTtlMs);
        }
        else {
            this.drafts.delete(key);
        }
    }
    /** Hub send observer hook: records recent sends by human actors (and user-queued workbench sends). */
    observeSend(actor, key) {
        if (!isHumanSendActor(actor))
            return;
        this.humanSends.set(key, this.clock());
    }
    /** Whether a Bot send into `key` should wait because the user is typing or sent recently. */
    blocked(key) {
        const t = this.clock();
        const draftUntil = this.drafts.get(key);
        if (draftUntil !== undefined) {
            if (t < draftUntil)
                return true;
            this.drafts.delete(key);
        }
        const sentAt = this.humanSends.get(key);
        if (sentAt !== undefined) {
            if (t - sentAt < this.sendCooldownMs)
                return true;
            this.humanSends.delete(key);
        }
        return false;
    }
    /** Waits until `key` is no longer blocked, throws if aborted, or throws the user-typing error after `maxMs`. */
    async wait(key, options = {}) {
        const maxMs = options.maxMs ?? this.defaultMaxMs;
        const stepMs = Math.max(1, options.stepMs ?? this.defaultStepMs);
        const deadline = this.clock() + maxMs;
        while (this.blocked(key)) {
            if (options.shouldAbort?.())
                throw new Error(INPUT_GUARD_ABORTED_MESSAGE);
            const remaining = deadline - this.clock();
            if (remaining <= 0) {
                throw new Error(INPUT_GUARD_TIMEOUT_MESSAGE);
            }
            await this.sleep(Math.min(stepMs, remaining));
        }
        if (options.shouldAbort?.())
            throw new Error(INPUT_GUARD_ABORTED_MESSAGE);
    }
}
