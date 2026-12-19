import type { CliAttentionView, CliRequestView } from "../../shared/cli-agents.ts";
import { looksSecret, maskText } from "../../shared/secrets.ts";
import type { ApnsProvider } from "./apns.ts";
import type { CliAttention } from "./cli-agents/attention.ts";
import type { CliAgentHub } from "./cli-agents/hub.ts";
import { hash, isExternalGroupConversationSql, now, type CoreStore, type Row } from "./store.ts";
import type { Vault } from "./vault.ts";

type Alert = { title: string; body: string; event: string } & (
  { cliSessionKey: string } | { botID: string; kind: "approval" | "reply" }
);

export function pushLine(value: string, fallback: string) {
  const line = value.replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, " ").replace(/\s+/g, " ").trim();
  if (!line || looksSecret(line)) return fallback;
  const chars = Array.from(line);
  return chars.length > 140 ? chars.slice(0, 139).join("") + "…" : line;
}

function cardBody(card: CliRequestView) {
  if (card.kind === "question") return card.questions?.[0]?.question || card.summary;
  if (card.kind === "permission") return card.tool + " " + card.summary;
  return card.kind === "secret-fill" ? "请填写密钥" : "请确认密钥使用请求";
}

export class WorkspacePush {
  otherWorkspaces?: () => CoreStore[];
  private closed = false;
  private recent = new Set<string>();

  constructor(
    private readonly store: CoreStore,
    private readonly provider: ApnsProvider,
    private readonly vault: Vault,
    private readonly authorize: (sessionId: string) => Promise<boolean>,
  ) {}

  close() { this.closed = true; }

  register(sessionId: string, data: Record<string, unknown>) {
    const { token, environment, bundleId, cliEnabled, replyBotIds } = data;
    if (data.platform !== "ios" || bundleId !== this.provider.topic || (environment !== "sandbox" && environment !== "production")
      || typeof token !== "string" || !/^(?:[0-9a-f]{2}){16,256}$/i.test(token)
      || typeof cliEnabled !== "boolean" || !Array.isArray(replyBotIds) || replyBotIds.length > 1000
      || replyBotIds.some(id => typeof id !== "string" || !id || id.length > 128)) throw new Error("推送设备参数无效");
    const client = this.store.get("SELECT client_instance_hash FROM client_sessions WHERE session_id=?", sessionId);
    if (!client) throw new Error("客户端登录已失效");
    // Use the installation bound at login. A caller cannot choose another device to replace.
    const deviceId = String(client.client_instance_hash ?? sessionId);
    const tokenHash = hash(token.toLowerCase()), at = now();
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
      // An APNs address can outlive a login or installation id. Revoke other
      // owners synchronously before committing the replacement registration.
      for (const other of this.otherWorkspaces?.() ?? []) {
        if (other !== this.store) other.run(
          "DELETE FROM apns_devices WHERE token_hash=? AND bundle_id=? AND environment=?",
          tokenHash, bundleId, environment,
        );
      }
    });
  }

  unregister(sessionId: string) {
    this.store.run("DELETE FROM apns_devices WHERE session_id=? AND workspace_id=? AND owner_user_id=?", sessionId, this.store.workspace, this.store.owner);
  }

  observe(hub: Pick<CliAgentHub, "session" | "requests" | "onRequests">, attention: Pick<CliAttention, "snapshot" | "onChange">) {
    // Seed both snapshots so a Core restart never replays the pending queue.
    const phase = (view: CliAttentionView) => view.phase === "decide" ? "decide:" + view.dispatch?.id : view.phase;
    const phases = (sessions: CliAttentionView[]) => new Map(sessions.map(s => [s.key, phase(s)]));
    let previous = phases(attention.snapshot().sessions);
    for (const card of hub.requests()) this.remember("card:" + card.id);
    const newCards = (cards: CliRequestView[], title: string) => {
      for (const card of cards) {
        if (card.expiresAt <= now()) continue;
        this.enqueue({ event: "card:" + card.id, cliSessionKey: card.key, title, body: cardBody(card) });
      }
    };
    hub.onRequests(message => {
      if (this.closed || message.type !== "requests") return;
      const session = hub.session(message.key);
      if (session?.online && !session.hidden && !session.archived) newCards(message.requests, session.title);
    });
    attention.onChange(({ sessions }) => {
      const before = previous;
      previous = phases(sessions);
      for (const view of sessions) {
        if (!view.counted || before.get(view.key) === phase(view)) continue;
        const session = hub.session(view.key);
        if (!session || session.hidden || session.archived) continue;
        if (view.phase === "needs_you") {
          // A card may precede the first list delta. Only show user-visible requests, never a held review.
          if (!session.online) continue;
          const cards = hub.requests(view.key);
          if (cards.length) { newCards(cards, session.title); continue; }
          if (session.state !== "waiting" || hub.requests(view.key, { includeHidden: true }).length) continue;
        }
        const body = view.phase === "error" ? "会话出错" : view.phase === "decide" ? view.dispatch?.question || "派活待你决定" : "等你处理";
        this.enqueue({ event: [view.key, phase(view), view.since].join(":"), cliSessionKey: view.key, title: session.title, body });
      }
    });
  }

  approval(callId: string) {
    const row = this.store.get(`SELECT a.id,b.id bot_id,b.name FROM approvals a JOIN tool_calls t ON t.id=a.tool_call_id
      JOIN bots b ON b.id=t.bot_id WHERE t.id=? AND a.status='pending' AND b.status='active'
      AND NOT ${isExternalGroupConversationSql("t.conversation_id", "gp")}`, callId);
    if (row) this.enqueue({ event: "approval:" + row.id, title: "需要你批准", body: String(row.name) + " · 等待审批", botID: String(row.bot_id), kind: "approval" });
  }

  published(messageId: string) {
    const row = this.store.get(`SELECT b.id,b.name,m.content FROM visible_agent_messages m JOIN bots b ON b.id=m.bot_id
      JOIN agent_inboxes i ON i.bot_id=b.id LEFT JOIN agent_topics p ON p.conversation_id=m.conversation_id
      WHERE m.id=? AND b.status='active' AND m.role='assistant' AND m.seq>COALESCE(p.read_seq,i.read_seq)
      AND NOT ${isExternalGroupConversationSql("m.conversation_id", "gp")}
      AND (m.source_key LIKE 'answer:%' OR m.source_key LIKE 'routine-report:%' OR m.source_key LIKE 'job-report:%')`, messageId);
    if (row && String(row.content).trim()) this.enqueue({ event: "reply:" + messageId, title: String(row.name), body: String(row.content), botID: String(row.id), kind: "reply" });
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
    const aps = { alert: { title: line(alert.title, "NexBot"), body: line(alert.body, "有新消息") }, sound: "default" };
    const link = "cliSessionKey" in alert ? { cliSessionKey: alert.cliSessionKey } : { botID: alert.botID, kind: alert.kind };
    const collapseId = hash("cliSessionKey" in alert ? "cli:" + alert.cliSessionKey : alert.event);
    await Promise.allSettled(devices.map(device => this.send(device, collapseId, JSON.stringify({ aps, ...link, pushSession: device.session_id }))));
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
      return;
    }
    const error = status === 200 ? null : reason && /^[A-Za-z]{1,64}$/.test(reason) ? reason : "HTTP " + status;
    const retry = error ? now() + (status >= 500 ? 900_000 : 60_000) : 0;
    this.store.run("UPDATE apns_devices SET last_error=?,retry_after=? WHERE " + where, error, retry, ...binding);
  }
}
