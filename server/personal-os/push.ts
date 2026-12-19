import type { CliAttentionView, CliRequestView } from "../../shared/cli-agents.ts";
import { looksSecret, maskText } from "../../shared/secrets.ts";
import type { ApnsProvider } from "./apns.ts";
import type { CliAttention } from "./cli-agents/attention.ts";
import type { CliAgentHub } from "./cli-agents/hub.ts";
import { hash, isExternalGroupConversationSql, now, type CoreStore, type Row } from "./store.ts";
import { markMobileRoots } from "./cli-agents/mobile-notify.ts";
import { publicModelFailure } from "./model-errors.ts";
import { formatApprovalLine, formatErrorLine, notificationText, requestPreview, stripReportHeading } from "./notification-preview.ts";
import { LiveActivities, type LiveActivityItem } from "./live-activity.ts";
import type { Vault } from "./vault.ts";

type Alert = { title: string; body: string; event: string } & (
  | { cliSessionKey: string; completed?: boolean }
  | { botID: string; kind: "approval" | "reply"; urgent?: boolean; liveKey?: string }
);

export function pushLine(value: string, fallback: string) {
  const line = value.replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, " ").replace(/\s+/g, " ").trim();
  if (!line || looksSecret(line)) return fallback;
  const chars = Array.from(line);
  return chars.length > 140 ? chars.slice(0, 139).join("") + "…" : line;
}

export class WorkspacePush {
  otherWorkspaces?: () => CoreStore[];
  private closed = false;
  private readonly live: LiveActivities;
  private readonly lastSound = new Map<string, number>();
  private recent = new Set<string>();

  constructor(
    private readonly store: CoreStore,
    private readonly provider: ApnsProvider,
    private readonly vault: Vault,
    private readonly authorize: (sessionId: string) => Promise<boolean>,
  ) { this.live = new LiveActivities(store, provider, authorize); }

  close() { this.closed = true; this.live.close(); }

  activityChanged() { this.live.changed(); }

  refreshDevices() { this.live.refreshHasActiveDevices(); }

  observeBots(botSnapshot: () => LiveActivityItem[]) {
    this.live.botSnapshot = botSnapshot;
  }

  register(sessionId: string, data: Record<string, unknown>) {
    const { token, environment, bundleId, cliEnabled, replyBotIds, activityToken, activityBotEnabled } = data;
    if (activityToken != null && (typeof activityToken !== "string" || !/^(?:[0-9a-f]{2}){16,256}$/i.test(activityToken))) {
      throw new Error("实时活动令牌无效");
    }
    if (activityBotEnabled != null && typeof activityBotEnabled !== "boolean") {
      throw new Error("实时活动配置无效");
    }
    if (data.platform !== "ios" || bundleId !== this.provider.topic || (environment !== "sandbox" && environment !== "production")
      || typeof token !== "string" || !/^(?:[0-9a-f]{2}){16,256}$/i.test(token)
      || typeof cliEnabled !== "boolean" || !Array.isArray(replyBotIds) || replyBotIds.length > 1000
      || replyBotIds.some(id => typeof id !== "string" || !id || id.length > 128)) throw new Error("推送设备参数无效");
    const client = this.store.get("SELECT client_instance_hash FROM client_sessions WHERE session_id=?", sessionId);
    if (!client) throw new Error("客户端登录已失效");
    // Use the installation bound at login. A caller cannot choose another device to replace.
    const deviceId = String(client.client_instance_hash ?? sessionId);
    const tokenHash = hash(token.toLowerCase()), at = now();
    const botLive = activityBotEnabled === true;
    // Older iOS clients omit `activityBotEnabled` and bind Live Activity to `cliEnabled`.
    const liveToken = (cliEnabled || botLive) && typeof activityToken === "string" ? activityToken.toLowerCase() : null;
    const liveHash = liveToken ? hash(liveToken) : null;
    this.store.transaction(() => {
      this.store.run(`DELETE FROM apns_devices WHERE workspace_id=? AND owner_user_id=? AND device_id=?
        AND bundle_id=? AND environment=? AND token_hash<>?`, this.store.workspace, this.store.owner, deviceId, bundleId, environment, tokenHash);
      this.store.run(`INSERT INTO apns_devices(token_hash,token_ciphertext,workspace_id,owner_user_id,session_id,device_id,
        platform,environment,bundle_id,cli_enabled,reply_bot_ids,created_at,updated_at)
        VALUES(?,?,?,?,?,?,'ios',?,?,?,?,?,?)
        ON CONFLICT(token_hash) DO UPDATE SET token_ciphertext=excluded.token_ciphertext,session_id=excluded.session_id,
        device_id=excluded.device_id,environment=excluded.environment,bundle_id=excluded.bundle_id,
        cli_enabled=excluded.cli_enabled,reply_bot_ids=excluded.reply_bot_ids,updated_at=MAX(updated_at+1,excluded.updated_at)`,
        tokenHash, this.store.encrypt(token.toLowerCase()), this.store.workspace, this.store.owner, sessionId, deviceId,
        environment, bundleId, Number(cliEnabled), JSON.stringify([...new Set(replyBotIds)]), at, at);
      if (liveHash) this.store.run("UPDATE apns_devices SET activity_token=NULL,activity_hash=NULL WHERE activity_hash=? AND token_hash<>?", liveHash, tokenHash);
      this.store.run("UPDATE apns_devices SET activity_token=?,activity_hash=?,activity_bot_enabled=? WHERE token_hash=?",
        liveToken ? this.store.encrypt(liveToken) : null, liveHash, Number(botLive), tokenHash);
      // An APNs address can outlive a login or installation id. Revoke other
      // owners synchronously before committing the replacement registration.
      for (const other of this.otherWorkspaces?.() ?? []) {
        if (other === this.store) continue;
        if (liveHash) other.run("UPDATE apns_devices SET activity_token=NULL,activity_hash=NULL WHERE activity_hash=?", liveHash);
        other.run(
          "DELETE FROM apns_devices WHERE token_hash=? AND bundle_id=? AND environment=?",
          tokenHash, bundleId, environment,
        );
      }
    });
    this.live.deviceChanged(Boolean(liveToken));
  }

  unregister(sessionId: string) {
    this.store.run("DELETE FROM apns_devices WHERE session_id=? AND workspace_id=? AND owner_user_id=?", sessionId, this.store.workspace, this.store.owner);
    this.live.deviceChanged(false);
  }

  observe(hub: Pick<CliAgentHub, "session" | "requests" | "onRequests" | "mobileRoots">, attention: Pick<CliAttention, "snapshot" | "onChange">) {
    const root = (key: string) => {
      const session = hub.session(key);
      return session && markMobileRoots(this.store, [session])[0].mobileNotify ? session : null;
    };
    this.live.snapshot = () => {
      const views = attention.snapshot().sessions.filter(v => !v.dispatch && v.phase !== "idle");
      const roots = hub.mobileRoots(views.map(v => v.key));
      return views.filter(v => roots.has(v.key));
    };
    // Seed both snapshots so a Core restart never replays the pending queue.
    const phase = (view: CliAttentionView) => view.phase === "decide" ? "decide:" + view.dispatch?.id
      : ["done", "asked", "error"].includes(view.phase) ? view.phase + ":" + view.since : view.phase;
    const phases = (sessions: CliAttentionView[]) => new Map(sessions.map(s => [s.key, phase(s)]));
    let previous = phases(attention.snapshot().sessions);
    for (const card of hub.requests()) this.remember("card:" + card.id);
    const newCards = (cards: CliRequestView[], title: string) => {
      for (const card of cards) {
        if (card.expiresAt <= now()) continue;
        this.enqueue({ event: "card:" + card.id, cliSessionKey: card.key, title, body: requestPreview(card, text => notificationText(this.vault, text)) });
      }
    };
    hub.onRequests(message => {
      if (this.closed || message.type !== "requests") return;
      const session = root(message.key);
      if (session?.online && !session.hidden && !session.archived) newCards(message.requests.filter(c => c.key === message.key), session.title);
    });
    attention.onChange(({ sessions }) => {
      this.live.changed();
      const before = previous;
      previous = phases(sessions);
      for (const view of sessions) {
        if (view.dispatch || (!view.counted && view.phase !== "asked" && view.phase !== "done") || before.get(view.key) === phase(view)) continue;
        const session = root(view.key);
        if (!session || session.hidden || session.archived) continue;
        if (view.phase === "needs_you") {
          // A card may precede the first list delta. Only show user-visible requests, never a held review.
          if (!session.online) continue;
          const cards = hub.requests(view.key);
          if (cards.length) { newCards(cards, session.title); continue; }
          if (session.state !== "waiting" || hub.requests(view.key, { includeHidden: true }).length) continue;
        }
        const fallback = view.phase === "error" ? "运行出错" : view.phase === "decide" ? "需要你拍板决定"
          : view.phase === "asked" ? "有个问题等你确认" : view.phase === "done" ? "查看最新回复" : "需要你确认一下";
        const body = view.phase === "error"
          ? formatErrorLine(view.mobilePreview, fallback)
          : view.mobilePreview || fallback;
        this.enqueue({ event: [view.key, phase(view), view.since].join(":"), cliSessionKey: view.key,
          title: view.mobileTitle ?? session.title, body, completed: view.phase === "done" });
      }
    });
  }

  approval(callId: string) {
    this.live.changed();
    const row = this.store.get(`SELECT a.id,b.id bot_id,b.name,t.tool_name FROM approvals a JOIN tool_calls t ON t.id=a.tool_call_id
      JOIN bots b ON b.id=t.bot_id WHERE t.id=? AND a.status='pending' AND b.status='active'
      AND a.expires_at>? AND NOT ${isExternalGroupConversationSql("t.conversation_id", "gp")}
      AND NOT EXISTS (SELECT 1 FROM group_task_origins g WHERE g.task_id=t.task_id AND g.execution=1)`, callId, now());
    if (row) this.enqueue({ event: "approval:" + row.id, title: String(row.name), body: formatApprovalLine(String(row.tool_name ?? ""), "", false), botID: String(row.bot_id), kind: "approval" });
  }

  published(messageId: string) {
    const row = this.store.get(
      `SELECT b.id, b.name, m.content, m.role, m.kind, m.source_key,
              r.state AS job_state, r.summary AS job_summary, r.question AS job_question,
              t.status AS task_status
       FROM visible_agent_messages m
       JOIN bots b ON b.id = m.bot_id
       JOIN agent_inboxes i ON i.bot_id = b.id
       LEFT JOIN agent_topics p ON p.conversation_id = m.conversation_id
       LEFT JOIN agent_job_reports r ON m.source_key = 'job-report:' || r.id
       LEFT JOIN tasks t ON t.id = m.task_id
       WHERE m.id = ? AND b.status = 'active'
         AND NOT ${isExternalGroupConversationSql("m.conversation_id", "gp")}
         AND m.content <> '[已遗忘]'
         AND m.seq > COALESCE(p.read_seq, i.read_seq)
         AND (
           (m.source_key LIKE 'answer:%' AND m.role = 'assistant')
           OR ((m.source_key LIKE 'routine-report:%' OR m.source_key LIKE 'job-report:%')
               AND (m.role = 'assistant' OR (m.role = 'system' AND m.kind = 'error')))
         )`,
      messageId,
    );
    if (!row || !String(row.content).trim()) return;
    const sourceKey = String(row.source_key ?? "");
    const isJobReport = sourceKey.startsWith("job-report:");
    const isRoutineReport = sourceKey.startsWith("routine-report:");
    if (isRoutineReport && row.task_status === "cancelled") return;
    if (isJobReport || isRoutineReport) this.live.changed();

    const botID = String(row.id);
    let body: string;
    let urgent = false;
    let liveKey: string | undefined;

    if (isJobReport) {
      const state = String(row.job_state ?? "");
      const fallbackBody = stripReportHeading(String(row.content));
      if (state === "failed" || state === "blocked" || row.kind === "error") {
        const raw = state === "failed" ? publicModelFailure(String(row.job_summary ?? fallbackBody)) : String(row.job_summary ?? fallbackBody);
        body = formatErrorLine(notificationText(this.vault, raw), state === "blocked" ? "任务暂时受阻" : "运行出错");
        urgent = true;
      } else if (state === "question") {
        body = notificationText(this.vault, String(row.job_question || row.job_summary || fallbackBody), true) || "有个问题等你确认";
        urgent = true;
      } else {
        body = notificationText(this.vault, String(row.job_summary ?? fallbackBody)) || "查看最新回复";
        liveKey = `bot:${botID}:report:${messageId}`;
      }
    } else if (isRoutineReport) {
      const stripped = stripReportHeading(String(row.content));
      if (row.kind === "error" || row.task_status === "failed") {
        body = formatErrorLine(notificationText(this.vault, stripped), "运行出错");
        urgent = true;
      } else {
        body = notificationText(this.vault, stripped) || "查看最新回复";
        liveKey = `bot:${botID}:report:${messageId}`;
      }
    } else {
      body = notificationText(this.vault, String(row.content)) || "发来新消息";
    }

    this.enqueue({
      event: "reply:" + messageId,
      title: String(row.name),
      body,
      botID,
      kind: "reply",
      ...(urgent ? { urgent: true } : {}),
      ...(liveKey ? { liveKey } : {}),
    });
  }

  private remember(event: string) {
    if (this.recent.has(event)) return false;
    this.recent.add(event);
    if (this.recent.size > 2048) this.recent.delete(this.recent.values().next().value!);
    return true;
  }

  private enqueue(alert: Alert) {
    void this.deliver(alert).catch(() => { /* notifications must not interrupt the task */ });
  }

  async deliver(alert: Alert) {
    if (this.closed || !this.remember(alert.event)) return;
    const devices = this.store.all(`SELECT * FROM apns_devices WHERE workspace_id=? AND owner_user_id=? AND bundle_id=? AND retry_after<=?`,
      this.store.workspace, this.store.owner, this.provider.topic, now()).filter(device => "cliSessionKey" in alert
        ? device.cli_enabled : alert.kind === "approval" || JSON.parse(String(device.reply_bot_ids)).includes(alert.botID));
    if (!devices.length) return;
    const entries = this.vault.allMaskEntries();
    const line = (text: string, fallback: string) => pushLine(maskText(text, entries, { external: true }).text, fallback);
    const thread = hash("cliSessionKey" in alert ? "cli:" + alert.cliSessionKey : "bot:" + alert.botID);
    const at = now();
    const quiet = ("cliSessionKey" in alert ? Boolean(alert.completed) : alert.kind === "reply" && !alert.urgent)
      || at - (this.lastSound.get(thread) ?? 0) < 30_000;
    if (!quiet) {
      this.lastSound.set(thread, at);
      for (const [key, time] of this.lastSound) if (at - time >= 30_000) this.lastSound.delete(key);
    }
    const aps = { alert: { title: line(alert.title, "NexBot"), body: line(alert.body, "有新消息") },
      "thread-id": thread, ...(quiet ? { "interruption-level": "passive" } : { sound: "default" }) };
    const link = "cliSessionKey" in alert ? { cliSessionKey: alert.cliSessionKey } : { botID: alert.botID, kind: alert.kind };
    const collapseId = "cliSessionKey" in alert || alert.kind === "reply" ? thread : hash(alert.event);
    await Promise.allSettled(devices.map(device => {
      const send = () => this.send(device, collapseId, JSON.stringify({ aps, ...link, pushSession: device.session_id }));
      if ("cliSessionKey" in alert && alert.completed && device.activity_token && device.cli_enabled) {
        this.live.onFailure(device, alert.cliSessionKey, send);
        return;
      }
      if (!("cliSessionKey" in alert) && alert.liveKey && device.activity_token && device.activity_bot_enabled) {
        this.live.onFailure(device, alert.liveKey, send);
        return;
      }
      return send();
    }));
  }

  private async send(device: Row, collapseId: string, payload: string) {
    const binding = [device.token_hash, device.session_id, device.updated_at];
    const where = "token_hash=? AND session_id=? AND updated_at=?";
    if (!await this.authorize(String(device.session_id)) || this.closed ||
      !this.store.get("SELECT 1 FROM apns_devices WHERE " + where + " AND retry_after<=?", ...binding, now())) return;
    let status = 0, reason: string | undefined;
    try {
      ({ status, reason } = await this.provider.send({
        environment: device.environment === "sandbox" ? "sandbox" : "production",
        token: this.store.decrypt(String(device.token_ciphertext)), collapseId, payload,
      }));
    } catch { reason = "TransportError"; }
    // An old APNs response cannot remove a replacement registration.
    if (this.closed) return;
    if (status === 410 || reason === "BadDeviceToken" || reason === "Unregistered") {
      this.store.run("DELETE FROM apns_devices WHERE " + where, ...binding);
      this.live.refreshHasActiveDevices();
      return;
    }
    const error = status === 200 ? null : reason && /^[A-Za-z]{1,64}$/.test(reason) ? reason : "HTTP " + status;
    const retry = error ? now() + (status >= 500 ? 900_000 : 60_000) : 0;
    this.store.run("UPDATE apns_devices SET last_error=?,retry_after=? WHERE " + where, error, retry, ...binding);
  }
}
