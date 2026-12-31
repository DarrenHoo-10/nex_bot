import type { CliItem, CliRequestView, CliSessionKey, CliSessionView } from "../../../shared/cli-agents";
import type { CliWorkbenchSession } from "./api";
import { attentionBadge, isUnreadResult, type AttentionSnapshot, type CliAttentionView } from "./attention";
import { isLaunchKey } from "./launch-key";
import { requestBody } from "./notifications";
import { MESSAGE_CONFIRM_TOOL, pendingOf, type RequestStore } from "./requests";
import { askedSession, isChildSession, listTitle, sessionStatusLabel, sessionTone } from "./session-model";
import { conversationTurns } from "./transcript";

export type FloatTone = ReturnType<typeof sessionTone>;
export interface FloatRow {
  session: CliSessionView;
  key: CliSessionKey;
  title: string;
  tone: FloatTone;
  label: string;
  request?: CliRequestView;
  /** undefined before a snapshot (including legacy Core), null for a quiet session. */
  attention?: CliAttentionView | null;
}

/** Keep a live group's order stable while dropping sessions that left the group. */
export function reconcileSessionOrder(previous: readonly CliSessionKey[], current: readonly CliSessionKey[]): CliSessionKey[] {
  const visible = new Set(current);
  const next = previous.filter(key => visible.has(key));
  const known = new Set(next);
  for (const key of current) if (!known.has(key)) {
    known.add(key);
    next.push(key);
  }
  return next;
}

export function floatRows(sessions: readonly CliSessionView[], tree: readonly CliWorkbenchSession[], store: RequestStore,
  now: number, workerName: (key: CliSessionKey) => string | undefined, attention?: AttentionSnapshot, childKeys: ReadonlySet<CliSessionKey> = new Set()): FloatRow[] {
  const metadata = new Map(tree.map(row => [row.sessionKey, row]));
  const rows: FloatRow[] = [];
  for (const session of sessions) {
    const key = session.key, meta = metadata.get(key);
    if (session.hidden || session.archived || meta?.archived || isChildSession(session, meta, childKeys) || isLaunchKey(key)) continue;
    const pending = pendingOf(store, key, now);
    const shown = askedSession(session, pending.length);
    const request = session.online ? pending[0]?.view : undefined;
    const view = attention?.byKey.get(key);
    const tone = view?.counted ? "waiting" : sessionTone(shown);
    const badge = view && attentionBadge(view, pending.length);
    const label = request?.kind === "question" ? "等你选择" : request?.kind === "permission" ? "等你批准"
      : badge && (view?.counted || (tone !== "waiting" && tone !== "offline")) ? badge.label : sessionStatusLabel(shown);
    rows.push({ session, key, title: listTitle(session, meta?.title, workerName(key)), tone, label, request,
      attention: attention ? view ?? null : undefined });
  }
  return rows.sort((a, b) => b.session.lastActivityAt - a.session.lastActivityAt);
}

export function requestPreview(request: CliRequestView) {
  if (request.kind === "secret-fill" || request.kind === "secret-reveal") return "有一项密钥请求等你处理";
  if (request.kind === "permission" && request.tool !== MESSAGE_CONFIRM_TOOL) return `${request.tool || "操作"} 等你批准`;
  return requestBody(request);
}

export function replyPreview(items: readonly CliItem[], since: number) {
  // Use the transcript's own final-reply classification, including on older Core versions.
  const turn = conversationTurns(items, false).at(-1);
  if (!turn || turn.info.state !== "ended" || !turn.conclusion || turn.conclusion === turn.info.provisionalId) return;
  const reply = turn.blocks.find(block => block.id === turn.conclusion);
  if (reply?.kind !== "assistant" || reply.item.ts <= since || reply.item.replyPhase === "artifact") return;
  const text = reply.item.text.replace(/\s+/g, " ").trim();
  if (text) return { id: reply.id, text: text.length > 80 ? text.slice(0, 79) + "…" : text };
}

type Observation = { tone: FloatTone; at: number; since: number; requestId?: string; result?: number; hasSnapshot: boolean };
export type FloatSignal = { key: CliSessionKey; kind: "waiting"; text: string }
  | { key: CliSessionKey; kind: "ended" | "check"; since: number; text: string };

/** The directory and pending requests have separate initial snapshots. Keep the
 * last request ID through a replay, even while the request store is being reset. */
export class FloatTracker {
  private previous?: Map<CliSessionKey, Observation>;
  constructor(private readonly openedAt: number) {}

  observe(rows: readonly FloatRow[]): FloatSignal[] {
    const next = new Map<CliSessionKey, Observation>();
    const signals: FloatSignal[] = [];
    for (const { key, session, tone, request, label, attention } of rows) {
      const old = this.previous?.get(key);
      const at = session.lastActivityAt;
      const since = old?.tone === "running" ? old.since : old?.at ?? at;
      const result = isUnreadResult(attention?.phase) || attention?.phase === "error" || attention?.phase === "decide"
        ? attention?.since : undefined;
      next.set(key, { tone, at, since, requestId: request?.id ?? old?.requestId, result, hasSnapshot: attention !== undefined });
      if (!this.previous || tone === "offline") continue;
      if (tone === "waiting") {
        const fresh = request && request.id !== old?.requestId && request.createdAt >= this.openedAt;
        const waiting = old && old.tone !== "waiting" && old.tone !== "offline" && session.state === "waiting";
        const actionable = old?.hasSnapshot && result !== undefined && old.result !== result;
        if (fresh || ((waiting || actionable) && !request)) signals.push({ key, kind: "waiting", text: request ? requestPreview(request) : label });
      } else if (attention !== undefined) {
        // Core owns grace, read state and coordinator routing. A raw transition
        // to idle cannot announce a new result once we have an attention feed.
        if (old?.hasSnapshot && result !== undefined && result !== old.result) {
          signals.push({ key, kind: "ended", since: old.since, text: attention?.phase === "asked" ? label
            : tone === "stopped" ? "会话已停止" : "本轮已结束" });
        }
      } else if (old?.tone === "running" && (tone === "idle" || tone === "stopped")) {
        signals.push({ key, kind: "ended", since, text: tone === "idle" ? "本轮已结束" : "会话已停止" });
      } else if (old && (old.tone === "idle" || old.tone === "waiting") && tone === "idle" && at > old.at && at >= this.openedAt) {
        // A short turn can start and finish between two directory updates.
        signals.push({ key, kind: "check", since: old.at, text: "" });
      }
    }
    this.previous = next;
    return signals;
  }
}
