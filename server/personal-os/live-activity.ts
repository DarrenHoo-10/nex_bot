import type { CliAttentionView } from "../../shared/cli-agents.ts";
import type { ApnsProvider } from "./apns.ts";
import { publicModelFailure } from "./model-errors.ts";
import { clipPreview, formatApprovalLine, formatErrorLine, notificationText, stripReportHeading } from "./notification-preview.ts";
import { hash, isExternalGroupConversationSql, now, type CoreStore, type Row } from "./store.ts";
import type { Vault } from "./vault.ts";

export type ActivityPhase = "error" | "needs_you" | "decide" | "asked" | "done" | "working";
export type ActivitySource = "agent" | "bot";

export type LiveActivityItem = {
  key: string;
  phase: ActivityPhase;
  rank: number;
  title: string;
  preview: string;
  since: number;
  source: ActivitySource;
  botId?: string;
};

export type ActivityRow = {
  key: string;
  phase: ActivityPhase;
  title: string;
  preview: string;
  since: number;
  source?: ActivitySource;
  botId?: string;
};

export type ActivityState = {
  items: ActivityRow[];
  working: number;
  unread: number;
  waiting: number;
  phase: ActivityPhase | "idle";
  key: string;
  source?: ActivitySource;
  botId?: string;
};

const ACTIVE_PHASES = new Set<string>(["needs_you", "error", "asked", "working", "done"]);
const WAITING_PHASES = new Set<string>(["error", "needs_you", "decide", "asked"]);
const ENDING_EMPTY_MS = 60_000;
const ENDING_UNREAD_MS = 180_000;
const DEFAULT_DONE_REPORT_MAX_AGE_MS = 12 * 3600_000;
const DEFAULT_ALERT_REPORT_MAX_AGE_MS = 24 * 3600_000;
const MAX_APNS_BYTES = 4000;

function safeLabel(clean: (value: string) => string, raw: unknown, limit: number, fallback = "") {
  const value = typeof raw === "string" ? clean(raw) : "";
  return value ? clipPreview(value, limit) : fallback;
}

function formatBotTitle(clean: (value: string) => string, botNameRaw: unknown, subjectRaw?: unknown) {
  const botName = safeLabel(clean, botNameRaw, 18, "助手");
  const subject = safeLabel(clean, subjectRaw, 28);
  if (!subject || subject === botName) return botName;
  return clipPreview(`${botName} · ${subject}`, 48);
}

/**
 * Generates sanitized, deduplicated Bot items eligible for the unified iOS Live Activity.
 * Shared between `GET /api/state` (foreground local updates) and `LiveActivities` (APNs updates).
 * Excludes ordinary chat replies (`answer:*`), internal coordination (`cli-dispatch*`, `a2a-*`),
 * read or aged-out reports, stopped/archived/forgotten jobs, and raw tool arguments/secrets.
 */
export function botActivityItems(
  store: CoreStore,
  vault: Pick<Vault, "allMaskEntries">,
  options?: { at?: number; doneMaxAgeMs?: number; alertMaxAgeMs?: number },
): LiveActivityItem[] {
  const at = options?.at ?? now();
  const doneMaxAgeMs = options?.doneMaxAgeMs ?? DEFAULT_DONE_REPORT_MAX_AGE_MS;
  const alertMaxAgeMs = options?.alertMaxAgeMs ?? DEFAULT_ALERT_REPORT_MAX_AGE_MS;
  const clean = (value: string, question = false) => notificationText(vault, value, question);
  const items: LiveActivityItem[] = [];
  const representedJobs = new Set<string>();

  // 1. Pending Bot approvals (active bots, unfinished tasks, non-expired, non-group execution).
  const approvals = store.all(
    `SELECT a.id, a.created_at, t.bot_id, t.tool_name, b.name AS bot_name,
            j.id AS job_id, j.title AS job_title, o.name AS routine_name
     FROM approvals a
     JOIN tool_calls t ON t.id = a.tool_call_id
     JOIN tasks tk ON tk.id = t.task_id
     JOIN bots b ON b.id = t.bot_id
     LEFT JOIN agent_jobs j ON j.conversation_id = t.conversation_id AND j.stopped_at IS NULL
     LEFT JOIN routine_occurrences o ON o.task_id = t.task_id
     WHERE a.status = 'pending'
       AND a.expires_at > ?
       AND tk.ended_at IS NULL
       AND NOT ${isExternalGroupConversationSql("t.conversation_id", "gp")}
       AND b.status = 'active'
       AND NOT EXISTS (SELECT 1 FROM group_task_origins g WHERE g.task_id = t.task_id AND g.execution = 1)
     ORDER BY a.created_at DESC, a.rowid DESC`,
    at,
  );
  for (const row of approvals) {
    const botId = String(row.bot_id);
    if (row.job_id) representedJobs.add(String(row.job_id));
    items.push({
      key: `bot:${botId}:approval:${row.id}`,
      phase: "needs_you",
      rank: 10,
      title: formatBotTitle(clean, row.bot_name, row.job_title ?? row.routine_name),
      preview: formatApprovalLine(String(row.tool_name ?? ""), "", false),
      since: Number(row.created_at ?? at),
      source: "bot",
      botId,
    });
  }

  // 2. Active background jobs (running/queued or stalled mid-round; skip jobs already represented by an approval).
  const activeJobs = store.all(
    `SELECT j.id AS job_id, j.bot_id, j.title AS job_title, b.name AS bot_name,
            t.status AS task_status, t.created_at AS started_at,
            max(j.created_at, coalesce(j.progress_at, 0), coalesce(t.created_at, 0)) AS activity_at
     FROM agent_jobs j
     JOIN bots b ON b.id = j.bot_id
     JOIN tasks t ON t.rowid = (
       SELECT q.rowid FROM tasks q WHERE q.conversation_id = j.conversation_id ORDER BY q.created_at DESC, q.rowid DESC LIMIT 1
     )
     WHERE b.status = 'active'
       AND j.stopped_at IS NULL
       AND NOT ${isExternalGroupConversationSql("j.conversation_id", "gp")}
       AND t.ended_at IS NULL
       AND t.status <> 'cancelled'
       AND NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id = t.id)
     ORDER BY t.created_at DESC, j.rowid DESC`,
  );
  for (const row of activeJobs) {
    const jobId = String(row.job_id);
    if (representedJobs.has(jobId)) continue;
    const taskStatus = String(row.task_status ?? "");
    // A task awaiting an already-expired approval is excluded rather than misreported as running.
    if (taskStatus === "awaiting_approval") {
      representedJobs.add(jobId);
      continue;
    }
    representedJobs.add(jobId);
    const botId = String(row.bot_id);
    const stalled = taskStatus === "needs_reconciliation" || taskStatus === "paused";
    items.push({
      key: `bot:${botId}:job:${jobId}`,
      phase: stalled ? "error" : "working",
      rank: stalled ? 0 : 30,
      title: formatBotTitle(clean, row.bot_name, row.job_title),
      preview: stalled ? (taskStatus === "paused" ? "任务已暂停，等待恢复" : "任务需要核对后继续") : "",
      since: Number(stalled ? row.activity_at : (row.started_at ?? row.activity_at ?? at)),
      source: "bot",
      botId,
    });
  }

  // 3. Unread recent latest `job-report` per non-stopped, non-archived job (never duplicating active jobs).
  const alertSince = at - alertMaxAgeMs;
  const doneSince = at - doneMaxAgeMs;
  const jobReports = store.all(
    `SELECT j.id AS job_id, j.bot_id, j.title AS job_title, b.name AS bot_name,
            r.state AS report_state, r.summary, r.question,
            m.id AS message_id, m.created_at AS reported_at
     FROM agent_jobs j
     JOIN bots b ON b.id = j.bot_id
     JOIN agent_job_reports r ON r.rowid = (
       SELECT q.rowid FROM agent_job_reports q WHERE q.job_id = j.id ORDER BY q.created_at DESC, q.rowid DESC LIMIT 1
     )
     JOIN visible_agent_messages m ON m.id = r.message_id
     JOIN agent_inboxes i ON i.bot_id = m.bot_id
     LEFT JOIN agent_topics p ON p.conversation_id = m.conversation_id
     LEFT JOIN job_archive_state a ON a.job_id = j.id AND a.task_id = r.task_id
     WHERE b.status = 'active'
       AND j.stopped_at IS NULL
       AND NOT ${isExternalGroupConversationSql("j.conversation_id", "gp")}
       AND a.archived_at IS NULL
       AND NOT ${isExternalGroupConversationSql("m.conversation_id", "gp")}
       AND m.content <> '[已遗忘]'
       AND m.seq > COALESCE(p.read_seq, i.read_seq)
       AND m.created_at >= ?
       AND r.state IN ('ready', 'question', 'blocked', 'failed')
       AND NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id = r.task_id)
     ORDER BY m.created_at DESC, m.rowid DESC`,
    alertSince,
  );
  for (const row of jobReports) {
    const jobId = String(row.job_id);
    if (representedJobs.has(jobId)) continue;
    const state = String(row.report_state ?? "");
    const reportedAt = Number(row.reported_at ?? at);
    if (state === "ready" && reportedAt < doneSince) continue;
    representedJobs.add(jobId);
    const botId = String(row.bot_id);
    const title = formatBotTitle(clean, row.bot_name, row.job_title);
    let phase: ActivityPhase;
    let rank: number;
    let preview: string;
    if (state === "failed" || state === "blocked") {
      const raw = state === "failed" ? publicModelFailure(String(row.summary ?? "")) : String(row.summary ?? "");
      phase = "error";
      rank = 0;
      preview = formatErrorLine(clean(raw), state === "blocked" ? "任务暂时受阻" : "运行出错");
    } else if (state === "question") {
      phase = "asked";
      rank = 15;
      preview = clean(String(row.question || row.summary || ""), true) || "有个问题等你确认";
    } else {
      phase = "done";
      rank = 20;
      preview = clean(String(row.summary ?? "")) || "查看最新回复";
    }
    items.push({
      key: `bot:${botId}:report:${row.message_id}`,
      phase,
      rank,
      title,
      preview,
      since: reportedAt,
      source: "bot",
      botId,
    });
  }

  // 4. Unread recent `routine-report` per routine (excluding cancelled runs and older duplicates).
  const routineReports = store.all(
    `SELECT m.id AS message_id, m.bot_id, m.kind, m.content, m.created_at,
            b.name AS bot_name, o.routine_id, o.name AS routine_name, t.status AS task_status
     FROM visible_agent_messages m
     JOIN bots b ON b.id = m.bot_id
     JOIN agent_inboxes i ON i.bot_id = m.bot_id
     LEFT JOIN agent_topics p ON p.conversation_id = m.conversation_id
     LEFT JOIN tasks t ON t.id = m.task_id
     LEFT JOIN routine_occurrences o ON o.task_id = m.task_id
     WHERE b.status = 'active'
       AND m.source_key LIKE 'routine-report:%'
       AND (m.role = 'assistant' OR (m.role = 'system' AND m.kind = 'error'))
       AND COALESCE(t.status, '') <> 'cancelled'
       AND NOT ${isExternalGroupConversationSql("m.conversation_id", "gp")}
       AND m.content <> '[已遗忘]'
       AND m.seq > COALESCE(p.read_seq, i.read_seq)
       AND m.created_at >= ?
       AND (m.task_id IS NULL OR NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id = m.task_id))
     ORDER BY m.created_at DESC, m.rowid DESC
     LIMIT 30`,
    alertSince,
  );
  const seenRoutines = new Set<string>();
  for (const row of routineReports) {
    const routineKey = row.routine_id ? String(row.routine_id) : String(row.message_id);
    if (seenRoutines.has(routineKey)) continue;
    const isError = row.kind === "error" || row.task_status === "failed";
    const reportedAt = Number(row.created_at ?? at);
    if (!isError && reportedAt < doneSince) continue;
    seenRoutines.add(routineKey);
    const botId = String(row.bot_id);
    const content = String(row.content ?? "");
    const headingName = /^定时任务「([^」\n]+)」/.exec(content)?.[1];
    const body = stripReportHeading(content);
    const preview = isError
      ? formatErrorLine(clean(body), "运行出错")
      : clean(body) || "查看最新回复";
    items.push({
      key: `bot:${botId}:report:${row.message_id}`,
      phase: isError ? "error" : "done",
      rank: isError ? 0 : 20,
      title: formatBotTitle(clean, row.bot_name, row.routine_name ?? headingName),
      preview,
      since: reportedAt,
      source: "bot",
      botId,
    });
  }

  return items.sort((a, b) => a.rank - b.rank || b.since - a.since || a.key.localeCompare(b.key));
}

// Only Core-sanitized fields may be sent to the lock screen. Keep the two highest-priority rows.
export function activityState(views: CliAttentionView[], botItems: LiveActivityItem[] = []): ActivityState {
  const candidates: LiveActivityItem[] = [];
  for (const v of views) {
    if (v.dispatch || !ACTIVE_PHASES.has(v.phase)) continue;
    candidates.push({
      key: v.key,
      phase: v.phase as ActivityPhase,
      rank: v.rank,
      title: v.mobileTitle || "Agent 会话",
      preview: v.mobilePreview || "",
      since: v.since,
      source: "agent",
    });
  }
  for (const b of botItems) {
    if (!ACTIVE_PHASES.has(b.phase) && b.phase !== "decide") continue;
    candidates.push(b);
  }
  candidates.sort((a, b) => a.rank - b.rank || b.since - a.since || a.key.localeCompare(b.key));
  let working = 0;
  let unread = 0;
  let waiting = 0;
  for (const item of candidates) {
    if (item.phase === "working") working++;
    else if (item.phase === "done") unread++;
    else if (WAITING_PHASES.has(item.phase)) waiting++;
  }
  const rows: ActivityRow[] = candidates.slice(0, 2).map(v => ({
    phase: v.phase,
    key: v.key,
    since: v.since,
    title: v.title,
    preview: v.phase === "working" ? "" : v.preview,
    source: v.source,
    ...(v.botId ? { botId: v.botId } : {}),
  }));
  const top = candidates[0];
  return {
    items: rows,
    working,
    unread,
    waiting,
    phase: top?.phase ?? "idle",
    key: top?.key ?? "",
    ...(top ? { source: top.source } : {}),
    ...(top?.botId ? { botId: top.botId } : {}),
  };
}

function buildPayload(state: ActivityState, timestamp: number, end: boolean) {
  const encode = (candidate: ActivityState) => JSON.stringify({
    aps: {
      timestamp,
      event: end ? "end" : "update",
      "content-state": candidate,
      ...(end ? { "dismissal-date": timestamp - 1 } : { "stale-date": timestamp + 1800 }),
    },
  });
  let payload = encode(state);
  if (Buffer.byteLength(payload, "utf8") <= MAX_APNS_BYTES) return payload;
  for (const previewLimit of [80, 40, 0]) {
    const trimmed: ActivityState = {
      ...state,
      items: state.items.map(item => ({
        ...item,
        title: clipPreview(item.title, previewLimit === 0 ? 24 : 40),
        preview: previewLimit === 0 ? "" : clipPreview(item.preview, previewLimit),
      })),
    };
    payload = encode(trimmed);
    if (Buffer.byteLength(payload, "utf8") <= MAX_APNS_BYTES) return payload;
  }
  return encode({ ...state, items: [] });
}

type EndingEntry = { timer: NodeJS.Timeout; mode: "empty" | "unread"; fingerprint: string };

// A Live Activity token has a separate lifetime from the device token. Failure
// must never disable ordinary APNs alerts, particularly approvals.
export class LiveActivities {
  private timer?: NodeJS.Timeout;
  private ending = new Map<string, EndingEntry>();
  private sent = new Map<string, string>();
  private closed = false;
  private hasActiveDevices = false;
  private fallbacks = new Map<string, Array<{ key: string; send: () => Promise<void> }>>();
  snapshot?: () => CliAttentionView[];
  botSnapshot?: () => LiveActivityItem[];

  constructor(private store: CoreStore, private provider: ApnsProvider,
    private authorize: (session: string) => Promise<boolean>) {
    this.refreshHasActiveDevices();
  }

  close() {
    this.closed = true;
    this.fallbacks.clear();
    clearTimeout(this.timer);
    this.timer = undefined;
    for (const entry of this.ending.values()) clearTimeout(entry.timer);
    this.ending.clear();
  }

  refreshHasActiveDevices() {
    if (this.closed) { this.hasActiveDevices = false; return; }
    this.hasActiveDevices = Boolean(this.store.get(
      `SELECT 1 FROM apns_devices WHERE workspace_id=? AND owner_user_id=?
       AND bundle_id=? AND activity_token IS NOT NULL AND (cli_enabled=1 OR activity_bot_enabled=1) LIMIT 1`,
      this.store.workspace, this.store.owner, this.provider.topic,
    ));
    if (!this.hasActiveDevices) {
      for (const entry of this.ending.values()) clearTimeout(entry.timer);
      this.ending.clear();
      this.sent.clear();
    }
  }

  deviceChanged(hasLiveToken?: boolean) {
    if (this.closed) return;
    if (hasLiveToken) {
      this.hasActiveDevices = true;
      this.changed();
    } else {
      this.refreshHasActiveDevices();
    }
  }

  // A registration is not proof of delivery. If the activity was dismissed or
  // its update fails, still put the final reply in Notification Center.
  onFailure(device: Row, key: string, send: () => Promise<void>) {
    const id = String(device.activity_hash);
    const pending = this.fallbacks.get(id) ?? [];
    pending.push({ key, send });
    this.fallbacks.set(id, pending);
    this.hasActiveDevices = true;
    this.changed();
  }

  changed() {
    if (this.closed || this.timer || !this.hasActiveDevices || (!this.snapshot && !this.botSnapshot)) return;
    // Coalesce burst changes. Don't tear down the island during the 20s Agent
    // read grace period or immediately after a Bot report lands.
    this.timer = setTimeout(() => {
      this.timer = undefined;
      this.flush();
    }, 1500);
    this.timer.unref();
  }

  private clearEnding(id: string) {
    const existing = this.ending.get(id);
    if (!existing) return;
    clearTimeout(existing.timer);
    this.ending.delete(id);
  }

  private scheduleEnding(id: string, mode: "empty" | "unread", fingerprint: string) {
    const existing = this.ending.get(id);
    if (existing && existing.mode === mode && (mode === "empty" || existing.fingerprint === fingerprint)) return;
    this.clearEnding(id);
    const delay = mode === "unread" ? ENDING_UNREAD_MS : ENDING_EMPTY_MS;
    const timer = setTimeout(() => {
      this.ending.delete(id);
      this.flush(id);
    }, delay);
    timer.unref();
    this.ending.set(id, { timer, mode, fingerprint });
  }

  private flush(endDeviceId?: string) {
    if (this.closed || (!this.snapshot && !this.botSnapshot)) return;
    const devices = this.store.all(
      `SELECT * FROM apns_devices WHERE workspace_id=? AND owner_user_id=?
       AND bundle_id=? AND activity_token IS NOT NULL AND (cli_enabled=1 OR activity_bot_enabled=1)`,
      this.store.workspace, this.store.owner, this.provider.topic,
    );
    this.hasActiveDevices = devices.length > 0;
    const hashes = new Set(devices.map(d => String(d.activity_hash)));
    for (const key of this.sent.keys()) if (!hashes.has(key)) this.sent.delete(key);
    for (const key of this.ending.keys()) if (!hashes.has(key)) this.clearEnding(key);
    const orphanedFallbacks: Array<{ key: string; send: () => Promise<void> }> = [];
    for (const [key, pending] of this.fallbacks) {
      if (!hashes.has(key)) {
        this.fallbacks.delete(key);
        orphanedFallbacks.push(...pending);
      }
    }
    const targets = endDeviceId ? devices.filter(d => String(d.activity_hash) === endDeviceId) : devices;
    if (!targets.length && !orphanedFallbacks.length) return;

    const needsAgent = targets.some(d => Boolean(d.cli_enabled)) || orphanedFallbacks.some(p => !p.key.startsWith("bot:"));
    const needsBot = targets.some(d => Boolean(d.activity_bot_enabled)) || orphanedFallbacks.some(p => p.key.startsWith("bot:"));
    const agentViews = needsAgent && this.snapshot ? this.snapshot() : [];
    const botItems = needsBot && this.botSnapshot ? this.botSnapshot() : [];

    if (orphanedFallbacks.length) {
      const stillUnread = (key: string) =>
        agentViews.some(v => v.key === key && v.phase === "done")
        || botItems.some(b => b.key === key && b.phase === "done");
      void Promise.allSettled(orphanedFallbacks.filter(p => stillUnread(p.key)).map(p => p.send()));
    }
    if (!targets.length) return;

    for (const device of targets) {
      const id = String(device.activity_hash);
      const pending = this.fallbacks.get(id);
      if (pending) this.fallbacks.delete(id);
      const deviceAgent = device.cli_enabled ? agentViews : [];
      const deviceBot = device.activity_bot_enabled ? botItems : [];
      const state = activityState(deviceAgent, deviceBot);
      const stateFingerprint = JSON.stringify(state);
      let ending = endDeviceId === id && !pending?.length;
      if (state.waiting || state.working) {
        this.clearEnding(id);
        ending = false;
      } else if (!ending) {
        this.scheduleEnding(id, state.unread > 0 ? "unread" : "empty", stateFingerprint);
      }
      void this.update(device, state, ending).catch(() => false).then(ok => {
        if (!pending || this.closed) return;
        // A completion behind two higher-priority rows would otherwise never
        // surface. Only fall back while it is still unread.
        const stillUnread = (key: string) =>
          deviceAgent.some(v => v.key === key && v.phase === "done")
          || deviceBot.some(b => b.key === key && b.phase === "done");
        void Promise.allSettled(pending.filter(p =>
          stillUnread(p.key) && (!ok || !state.items.some(row => row.key === p.key && row.phase === "done")),
        ).map(p => p.send()));
      });
    }
  }

  private async update(device: Row, state: ActivityState, end: boolean) {
    const id = String(device.activity_hash);
    const fingerprint = JSON.stringify({ state, end });
    if (this.sent.get(id) === fingerprint) return true;
    const binding = [device.token_hash, device.session_id, device.updated_at, id];
    const where = "token_hash=? AND session_id=? AND updated_at=? AND activity_hash=? AND (cli_enabled=1 OR activity_bot_enabled=1)";
    if (!await this.authorize(String(device.session_id)) || this.closed ||
        !this.store.get("SELECT 1 FROM apns_devices WHERE " + where, ...binding)) return false;
    const timestamp = Math.floor(now() / 1000);
    const result = await this.provider.send({
      activity: true,
      environment: device.environment === "sandbox" ? "sandbox" : "production",
      token: this.store.decrypt(String(device.activity_token)),
      collapseId: hash("activity:" + id),
      payload: buildPayload(state, timestamp, end),
    });
    if (this.closed) return false;
    if (result.status === 410 || result.reason === "BadDeviceToken" || result.reason === "Unregistered" ||
        (end && result.status === 200)) {
      this.store.run("UPDATE apns_devices SET activity_token=NULL,activity_hash=NULL WHERE " + where, ...binding);
      this.sent.delete(id);
      this.clearEnding(id);
      this.refreshHasActiveDevices();
    } else if (result.status === 200) {
      this.sent.set(id, fingerprint);
    }
    return result.status === 200;
  }
}
