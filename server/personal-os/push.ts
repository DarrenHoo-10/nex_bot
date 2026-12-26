import { parseCliKey, type CliAttentionView, type CliRequestView } from "../../shared/cli-agents.ts";
import { defaultAppearance, parseAppearance } from "../../shared/personal-appearance.ts";
import { looksSecret } from "../../shared/secrets.ts";
import type { ApnsProvider } from "./apns.ts";
import { botMessagePreview, unreadBotMessage } from "./bot-notifications.ts";
import type { CliAttention } from "./cli-agents/attention.ts";
import type { CliAgentHub } from "./cli-agents/hub.ts";
import { hash, isExternalGroupConversationSql, now, type CoreStore, type Row } from "./store.ts";
import { markMobileRoots } from "./cli-agents/mobile-notify.ts";
import { formatApprovalLine, formatErrorLine, mobileDeviceSubtitle, notificationText, requestPreview } from "./notification-preview.ts";
import { LiveActivities, type LiveActivityItem } from "./live-activity.ts";
import type { Vault } from "./vault.ts";

type Alert = { title: string; subtitle?: string; body: string; event: string } & (
  | { cliSessionKey: string; completedAt?: number }
  | { botID: string; kind: "approval" | "reply"; urgent?: boolean; report?: boolean; reminderMessageId?: string }
);

function parseIdList(raw: unknown): string[] {
  try {
    const parsed = JSON.parse(String(raw ?? "[]"));
    return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === "string") : [];
  } catch { return []; }
}

function subscribed(device: Row, alert: Alert) {
  if (!device.alerts_enabled) return false;
  if ("cliSessionKey" in alert) return Boolean(device.cli_enabled);
  if (alert.kind === "approval") return true;
  if (device.reply_all_bots) return !parseIdList(device.muted_bot_ids).includes(alert.botID);
  return parseIdList(device.reply_bot_ids).includes(alert.botID);
}

function validIdList(value: unknown): value is string[] {
  return Array.isArray(value) && value.length <= 1000
    && value.every(id => typeof id === "string" && id.length > 0 && id.length <= 128);
}

export function pushLine(value: string, fallback: string) {
  const line = value.replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, " ").replace(/\s+/g, " ").trim();
  if (!line || looksSecret(line)) return fallback;
  const chars = Array.from(line);
  return chars.length > 140 ? chars.slice(0, 139).join("") + "…" : line;
}

export class WorkspacePush {
  allowReminder?: (botId: string, source: string) => boolean;
  otherWorkspaces?: () => CoreStore[];
  private closed = false;
  private readonly live: LiveActivities;
  private readonly lastSound = new Map<string, number>();
  private recent = new Set<string>();
  private pending = new Set<string>();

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
    this.live.changed();
  }

  register(sessionId: string, data: Record<string, unknown>) {
    const {
      token, environment, bundleId, cliEnabled, replyBotIds,
      activityToken, activityBotEnabled, activityCliEnabled,
      notificationsEnabled, replyMode, mutedBotIds, appearance = "system",
    } = data;
    if (activityToken != null && (typeof activityToken !== "string" || !/^(?:[0-9a-f]{2}){16,256}$/i.test(activityToken))) {
      throw new Error("实时活动令牌无效");
    }
    if ((activityBotEnabled != null && typeof activityBotEnabled !== "boolean")
      || (activityCliEnabled != null && typeof activityCliEnabled !== "boolean")) {
      throw new Error("实时活动配置无效");
    }
    if ((notificationsEnabled != null && typeof notificationsEnabled !== "boolean")
      || (replyMode != null && replyMode !== "all" && replyMode !== "selected")
      || (mutedBotIds != null && !validIdList(mutedBotIds))) {
      throw new Error("推送设备参数无效");
    }
    if ((appearance !== "system" && appearance !== "light" && appearance !== "dark")
      || data.platform !== "ios" || bundleId !== this.provider.topic || (environment !== "sandbox" && environment !== "production")
      || typeof token !== "string" || !/^(?:[0-9a-f]{2}){16,256}$/i.test(token)
      || typeof cliEnabled !== "boolean" || !validIdList(replyBotIds)) throw new Error("推送设备参数无效");
    const client = this.store.get("SELECT client_instance_hash FROM client_sessions WHERE session_id=?", sessionId);
    if (!client) throw new Error("客户端登录已失效");
    // Use the installation bound at login. A caller cannot choose another device to replace.
    const deviceId = String(client.client_instance_hash ?? sessionId);
    const tokenHash = hash(token.toLowerCase()), at = now();
    // Legacy clients omit `notificationsEnabled`, `replyMode`, `mutedBotIds`, and `activityCliEnabled`.
    // Keep their exact prior semantics so older devices are never silently widened.
    const alertsEnabled = notificationsEnabled !== false;
    const effectiveCli = alertsEnabled && cliEnabled;
    const replyAllBots = alertsEnabled && replyMode === "all";
    const storedReplyBots = alertsEnabled && !replyAllBots ? [...new Set(replyBotIds)] : [];
    const storedMutedBots = replyAllBots && Array.isArray(mutedBotIds) ? [...new Set(mutedBotIds)] : [];
    const botLive = activityBotEnabled === true;
    const cliLive = typeof activityCliEnabled === "boolean" ? activityCliEnabled : cliEnabled;
    const liveToken = (cliLive || botLive) && typeof activityToken === "string" ? activityToken.toLowerCase() : null;
    const liveHash = liveToken ? hash(liveToken) : null;
    this.store.transaction(() => {
      this.store.run(`DELETE FROM apns_devices WHERE workspace_id=? AND owner_user_id=? AND device_id=?
        AND bundle_id=? AND environment=? AND token_hash<>?`, this.store.workspace, this.store.owner, deviceId, bundleId, environment, tokenHash);
      this.store.run(`INSERT INTO apns_devices(token_hash,token_ciphertext,workspace_id,owner_user_id,session_id,device_id,
        platform,environment,bundle_id,cli_enabled,reply_bot_ids,created_at,updated_at)
        VALUES(?,?,?,?,?,?,'ios',?,?,?,?,?,?)
        ON CONFLICT(token_hash) DO UPDATE SET token_ciphertext=excluded.token_ciphertext,session_id=excluded.session_id,
        device_id=excluded.device_id,environment=excluded.environment,bundle_id=excluded.bundle_id,
        cli_enabled=excluded.cli_enabled,reply_bot_ids=excluded.reply_bot_ids,
        last_error=CASE WHEN apns_devices.session_id<>excluded.session_id OR apns_devices.environment<>excluded.environment THEN NULL ELSE apns_devices.last_error END,
        retry_after=CASE WHEN apns_devices.session_id<>excluded.session_id OR apns_devices.environment<>excluded.environment THEN 0 ELSE apns_devices.retry_after END,
        updated_at=MAX(updated_at+1,excluded.updated_at)`,
        tokenHash, this.store.encrypt(token.toLowerCase()), this.store.workspace, this.store.owner, sessionId, deviceId,
        environment, bundleId, Number(effectiveCli), JSON.stringify(storedReplyBots), at, at);
      if (liveHash) this.store.run("UPDATE apns_devices SET activity_token=NULL,activity_hash=NULL WHERE activity_hash=? AND token_hash<>?", liveHash, tokenHash);
      this.store.run(
        `UPDATE apns_devices
         SET activity_token=?,activity_hash=?,activity_bot_enabled=?,activity_cli_enabled=?,
             alerts_enabled=?,reply_all_bots=?,muted_bot_ids=?,appearance=?
         WHERE token_hash=?`,
        liveToken ? this.store.encrypt(liveToken) : null, liveHash, Number(botLive), Number(cliLive),
        Number(alertsEnabled), Number(replyAllBots), JSON.stringify(storedMutedBots), appearance, tokenHash,
      );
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
    const allViews = (snapshot: { sessions: CliAttentionView[]; mobileCompletions?: CliAttentionView[] }) => {
      if (!snapshot.mobileCompletions?.length) return snapshot.sessions;
      const seen = new Set(snapshot.sessions.map(s => s.key));
      return [...snapshot.sessions, ...snapshot.mobileCompletions.filter(v => !seen.has(v.key))];
    };
    const phases = (sessions: CliAttentionView[]) => new Map(sessions.map(s => [s.key, phase(s)]));
    const initial = allViews(attention.snapshot());
    let previous = phases(initial);
    for (const view of initial) {
      this.remember([view.key, phase(view), view.since].join(":"));
      for (const card of view.workerCards ?? []) this.remember("card:" + card.id);
    }
    for (const card of hub.requests()) this.remember("card:" + card.id);
    const cardIds = (views: CliAttentionView[]) => new Set(views.flatMap(v => v.workerCards?.map(c => c.id) ?? []));
    let previousCards = cardIds(initial);
    const deviceSubtitle = (deviceId: string | undefined) => {
      if (!deviceId) return undefined;
      const row = this.store.get(
        "SELECT name FROM devices WHERE id=? AND workspace_id=? AND owner_user_id=? AND status!='revoked'",
        deviceId, this.store.workspace, this.store.owner,
      );
      return mobileDeviceSubtitle(row?.name, text => notificationText(this.vault, text), deviceId);
    };
    const newCards = (cards: CliRequestView[]) => {
      for (const card of cards) {
        if (card.expiresAt <= now()) continue;
        const subtitle = card.mobileSubtitle ?? deviceSubtitle(parseCliKey(card.key)?.deviceId);
        this.enqueue({ event: "card:" + card.id, cliSessionKey: card.key, title: card.mobileTitle || "Agent 会话",
          ...(subtitle ? { subtitle } : {}),
          body: requestPreview(card, text => notificationText(this.vault, text)) });
      }
    };
    hub.onRequests(message => {
      if (this.closed || message.type !== "requests") return;
      const session = root(message.key);
      if (session?.online && !session.hidden && !session.archived) newCards(message.requests.filter(c => c.key === message.key));
    });
    attention.onChange((snapshot) => {
      this.live.changed();
      const views = allViews(snapshot);
      const before = previous;
      previous = phases(views);
      const priorCards = previousCards;
      previousCards = cardIds(views);
      for (const view of views) {
        if (view.dispatch || (!view.counted && view.phase !== "asked" && view.phase !== "done")) continue;
        const freshCards = view.workerCards?.filter(card => !this.recent.has("card:" + card.id)
          && !priorCards.has(card.id)) ?? [];
        const changed = before.get(view.key) !== phase(view);
        if (!changed && !freshCards.length) continue;
        const session = root(view.key);
        if (!session || session.hidden || session.archived) continue;
        for (const card of freshCards) {
          this.enqueue({ event: "card:" + card.id, cliSessionKey: view.key,
            title: view.mobileTitle || "Agent 会话", subtitle: view.mobileSubtitle, body: card.preview });
        }
        if (!changed || view.mobileSilent || (view.phase === "needs_you" && view.workerCards?.length)) continue;
        if (view.phase === "needs_you") {
          // A card may precede the first list delta. Only show user-visible requests, never a held review.
          if (!session.online) continue;
          const cards = hub.requests(view.key);
          if (cards.length) { newCards(cards); continue; }
          if (session.state !== "waiting" || hub.requests(view.key, { includeHidden: true }).length) continue;
        }
        const fallback = view.phase === "error" ? "运行出错" : view.phase === "decide" ? "需要你拍板决定"
          : view.phase === "asked" ? "有个问题等你确认" : view.phase === "done" ? "查看最新回复" : "需要你确认一下";
        const body = view.phase === "error"
          ? formatErrorLine(view.mobilePreview, fallback)
          : view.mobilePreview || fallback;
        const subtitle = view.mobileSubtitle ?? deviceSubtitle(session.deviceId);
        this.enqueue({ event: [view.key, phase(view), view.since].join(":"), cliSessionKey: view.key,
          title: view.mobileTitle || "Agent 会话", ...(subtitle ? { subtitle } : {}),
          body, completedAt: view.phase === "done" ? view.since : undefined });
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
    const row = unreadBotMessage(this.store, { messageId });
    if (!row) return;
    const { report, urgent, title, body } = botMessagePreview(this.vault, row);
    if (report) this.live.changed();
    this.enqueue({ event: "reply:" + messageId, title, body, botID: String(row.bot_id),
      reminderMessageId: String(row.source_key).startsWith("knowledge-reminder:") ? messageId : undefined,
      kind: "reply", urgent, report });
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
    if (this.closed || this.recent.has(alert.event)) return;
    const devices = this.store.all(`SELECT * FROM apns_devices WHERE workspace_id=? AND owner_user_id=? AND bundle_id=? AND retry_after<=?`,
      this.store.workspace, this.store.owner, this.provider.topic, now()).filter(device => subscribed(device, alert));
    if (!devices.length) return;
    const thread = hash("cliSessionKey" in alert ? "cli:" + alert.cliSessionKey : "bot:" + alert.botID);
    await Promise.allSettled(devices.map(device => {
      const key = JSON.stringify([alert.event, device.token_hash, device.session_id, device.device_id]);
      if (this.recent.has(key) || this.pending.has(key)) return Promise.resolve();
      this.pending.add(key);
      return this.send(device, alert, thread).then(delivered => {
        if (delivered) this.remember(key);
      }).finally(() => this.pending.delete(key));
    }));
  }

  /** The companion shown beside the alert. An uploaded picture never leaves Core, so it has no look. */
  private botLook(botID: string): string | undefined {
    const row = this.store.get("SELECT appearance_json FROM bot_appearance WHERE bot_id=?", botID);
    try {
      const look = row?.appearance_json ? parseAppearance(JSON.parse(String(row.appearance_json)))
        : defaultAppearance(botID, String(this.store.get("SELECT id FROM bots ORDER BY created_at,id LIMIT 1")?.id ?? ""));
      return look.kind === "plush" ? look.id : look.kind === "external" ? "external-" + look.id : undefined;
    } catch { return undefined; }
  }

  private async send(original: Row, alert: Alert, thread: string, retryPreflight = true): Promise<boolean> {
    if (this.closed) return false;
    let authorized = false;
    try { authorized = await this.authorize(String(original.session_id)); } catch { /* retry once below */ }
    if (this.closed) return false;
    if (!authorized) return retryPreflight ? this.send(original, alert, thread, false) : false;
    const device = this.store.get(`SELECT * FROM apns_devices WHERE workspace_id=? AND owner_user_id=? AND device_id=?
      AND session_id=? AND bundle_id=? AND environment=? AND retry_after<=?`, this.store.workspace, this.store.owner,
      original.device_id, original.session_id, this.provider.topic, original.environment, now());
    if (!device || !subscribed(device, alert)) return false;
    if (device.token_hash !== original.token_hash || device.updated_at !== original.updated_at) {
      // The registration may have rotated while authorization was in flight. Rebind once to
      // the current row so a one-shot publication does not lose the alert at this race window.
      return retryPreflight ? this.send(device, alert, thread, false) : false;
    }
    if ("botID" in alert && alert.reminderMessageId) {
      const row = unreadBotMessage(this.store, { messageId: alert.reminderMessageId });
      if (row?.bot_id !== alert.botID || !this.allowReminder?.(alert.botID, String(row.source_key))) return false;
    }
    const binding = [device.token_hash, device.session_id, device.updated_at];
    const where = "token_hash=? AND session_id=? AND updated_at=?";
    const at = now();
    const soundKey = JSON.stringify([device.session_id, device.device_id, device.environment, thread]);
    const completion = "cliSessionKey" in alert
      ? alert.completedAt !== undefined
      : alert.kind === "reply" && !alert.reminderMessageId && !alert.urgent;
    let delivery: { "interruption-level": "active" | "passive"; sound?: "default" };
    if (completion) {
      // Show completion results directly on the lock screen without sound or consuming urgent cooldown.
      delivery = { "interruption-level": "active" };
    } else if ("botID" in alert && alert.reminderMessageId) {
      delivery = { "interruption-level": "passive" };
    } else if (at - (this.lastSound.get(soundKey) ?? -Infinity) < 30_000) {
      delivery = { "interruption-level": "active" };
    } else {
      this.lastSound.set(soundKey, at);
      for (const [key, time] of this.lastSound) if (at - time >= 30_000) this.lastSound.delete(key);
      delivery = { "interruption-level": "active", sound: "default" };
    }
    const subtitle = mobileDeviceSubtitle(alert.subtitle, text => notificationText(this.vault, text));
    const aps = { alert: { title: pushLine(notificationText(this.vault, alert.title), "NexBot"),
      ...(subtitle ? { subtitle } : {}),
      body: pushLine(notificationText(this.vault, alert.body), "有新消息") },
      "thread-id": thread, "mutable-content": 1, category: "nexbot.message", ...delivery };
    const look = "cliSessionKey" in alert ? "green" : this.botLook(alert.botID);
    const link = "cliSessionKey" in alert ? { cliSessionKey: alert.cliSessionKey } : { botID: alert.botID, kind: alert.kind };
    const collapseId = "cliSessionKey" in alert || (alert.kind === "reply" && !alert.report) ? thread : hash(alert.event);
    const payload = JSON.stringify({ aps, ...link, ...(look ? { look } : {}), pushSession: device.session_id });
    let status = 0, reason: string | undefined;
    try {
      ({ status, reason } = await this.provider.send({
        environment: device.environment === "sandbox" ? "sandbox" : "production",
        token: this.store.decrypt(String(device.token_ciphertext)), collapseId, payload,
      }));
    } catch { reason = "TransportError"; }
    // An old APNs response cannot remove a replacement registration.
    if (this.closed) return false;
    if (status === 410 || reason === "BadDeviceToken" || reason === "Unregistered") {
      this.store.run("DELETE FROM apns_devices WHERE " + where, ...binding);
      this.live.refreshHasActiveDevices();
      return true;
    }
    const error = status === 200 ? null : reason && /^[A-Za-z]{1,64}$/.test(reason) ? reason : "HTTP " + status;
    const retry = error ? now() + (status >= 500 ? 900_000 : 60_000) : 0;
    this.store.run("UPDATE apns_devices SET last_error=?,retry_after=? WHERE " + where, error, retry, ...binding);
    return status === 200;
  }
}
