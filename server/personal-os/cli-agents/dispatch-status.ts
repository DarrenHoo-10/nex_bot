import type { BotCollaboration as Card, BotCollaborationMember as Member } from "../../../shared/bot-collaboration.ts";
import { parseCliKey } from "../../../shared/cli-agents.ts";
import { redactSecretsInText } from "../../../shared/redact.ts";
import { looksSecret } from "../../../shared/secrets.ts";
import type { CoreStore } from "../store.ts";
import { collaborationSnapshot } from "./bot-collaborations.ts";
import type { BotLinks } from "./bot-links.ts";
import { decisionColumns } from "./dispatch-decision.ts";
import type { CliAgentHub } from "./hub.ts";
import { dispatchText, plainLine, publicProse } from "./progress-line.ts";
import type { CliAgentTeamScheduler } from "./team.ts";
import { DISPATCH_TITLE_MAX, REVIEW_QUESTION_MAX } from "./tool-args.ts";

function line(value: string) {
  if (looksSecret(value) || redactSecretsInText(value) !== value) return "已隐藏";
  return plainLine(publicProse(value), true) || "未知";
}

function activity(member: Member) {
  const value = line(member.activity);
  return value === "未知" ? undefined : value;
}

function priority(card: Card) {
  if (card.endedAt !== null) return 3;
  if (card.question || card.requests.length || card.members.some(m => !m.replaced && m.status === "waiting")) return 0;
  if (card.members.some(m => !m.replaced && m.status === "failed")) return 1;
  return 2;
}

function ago(member: Member, at: number) {
  if (!member.seenAt || member.seenAt > at) return "没有最近动静";
  const seconds = Math.floor((at - member.seenAt) / 1000);
  return seconds < 60 ? `${seconds}秒前` : seconds < 3600 ? `${Math.floor(seconds / 60)}分钟前` : `${Math.floor(seconds / 3600)}小时前`;
}

const states = { running: "进行中", reviewing: "待验收", accepted: "已验收", cancelled: "已取消", needs_user: "等用户" };
const roles = { starting: "待启动", running: "执行中", waiting: "等待", reported: "已汇报", failed: "失败", stopped: "已停" };

function state(card: Card) {
  if (card.answer?.pending) return "用户已答，等继续";
  if (card.status === "reviewing" && card.members[0].status === "failed") return "执行失败，待验收";
  return states[card.status];
}

function current(card: Card) {
  if (card.endedAt !== null || card.question || card.status === "reviewing") return card.members[0];
  const currentMembers = card.members.filter(m => !m.replaced);
  const step = card.steps?.findLast(s => (s.state === "active" || s.state === "waiting") && currentMembers.some(m => m.name === s.member));
  return currentMembers.find(m => m.name === step?.member) ?? currentMembers.find(m => m.status === "failed") ?? card.members[0];
}

interface Snapshot { card: Card; source: string }

export class DispatchStatusReader {
  constructor(private store: CoreStore, private hub: CliAgentHub, private teams: CliAgentTeamScheduler,
    private links: Pick<BotLinks, "checkScope">, private excluded: (task: string, session: string) => boolean) {}

  private snapshots(taskId: string, args: Record<string, unknown>, at: number, summary = false): Snapshot[] {
    const task = this.store.get(`SELECT t.bot_id,t.conversation_id,t.authorized_session_id,l.origin,
        a.conversation_id AS main,p.conversation_id AS topic,j.id AS job,c.child_task_id AS child
      FROM tasks t JOIN bots b ON b.id=t.bot_id AND b.status='active'
      LEFT JOIN agent_task_links l ON l.task_id=t.id AND l.bot_id=t.bot_id
      LEFT JOIN assistant_conversations a ON a.bot_id=t.bot_id
      LEFT JOIN agent_topics p ON p.conversation_id=t.conversation_id AND p.bot_id=t.bot_id
      LEFT JOIN agent_jobs j ON j.conversation_id=t.conversation_id AND j.bot_id=t.bot_id
      LEFT JOIN a2a_messages c ON c.child_task_id=t.id AND c.receiver_bot_id=t.bot_id AND c.child_conversation_id=t.conversation_id
      WHERE t.id=? AND t.ended_at IS NULL AND t.workspace_id=? AND t.owner_user_id=?`, taskId, this.store.workspace, this.store.owner);
    if (!task || this.excluded(taskId, String(task.authorized_session_id)) || this.store.isExternalBot(String(task.bot_id))) return [];
    const group = this.links.checkScope({ task_id: taskId, bot_id: task.bot_id, tool_name: "cli.status" }, args);
    const main = !group && task.origin === "owner" && task.main === task.conversation_id;
    if (summary && !main) return [];
    if (!main && !group && !(task.topic && task.origin === "owner") && !(task.job && task.origin === "job") && !task.child) return [];

    const detail = !!(args.dispatchId || args.key);
    const where = group ? `d.group_id=? AND EXISTS(SELECT 1 FROM group_messages m WHERE m.group_id=d.group_id AND m.id=d.group_message_id AND m.deleted_at IS NULL)
      AND EXISTS(SELECT 1 FROM group_cli_sessions s WHERE s.group_id=d.group_id AND s.session_key=d.session_key)`
      : `d.group_id IS NULL AND NOT EXISTS(SELECT 1 FROM group_task_origins o JOIN tasks g ON g.id=o.task_id
          WHERE g.conversation_id=d.conversation_id AND o.execution=1)
        ${main ? "" : "AND d.conversation_id=?"}`;
    // Bound history before reading payloads. Open cards still need one request
    // snapshot to rank user actions and worker failures before ordinary work.
    const rows = this.store.all(`WITH visible AS (
      SELECT d.id,d.updated_at,d.rowid slot,d.status IN ('accepted','cancelled') ended FROM bot_cli_dispatches d
      WHERE d.bot_id=? AND ${where} ${args.dispatchId ? "AND d.id=?" : args.key ? "AND d.session_key=?" : ""}
        ${summary ? "AND (d.status IN ('running','reviewing','needs_user') OR d.updated_at>=?)" : ""}
    ), selected AS (
      SELECT * FROM visible WHERE ended=0 UNION ALL SELECT * FROM (
        SELECT * FROM visible WHERE ended=1 ORDER BY updated_at DESC,slot DESC LIMIT ${summary || detail ? 1 : 6}
      )
    ) SELECT d.*, ${decisionColumns}, CASE
        WHEN j.id IS NOT NULL THEN '后台任务' WHEN p.conversation_id IS NOT NULL THEN '话题'
        WHEN c.child_task_id IS NOT NULL THEN '委派' ELSE '' END source
      FROM selected v JOIN bot_cli_dispatches d ON d.id=v.id LEFT JOIN agent_jobs j ON j.conversation_id=d.conversation_id
      LEFT JOIN agent_topics p ON p.conversation_id=d.conversation_id
      LEFT JOIN a2a_messages c ON c.child_conversation_id=d.conversation_id
      ORDER BY v.ended,v.updated_at DESC,v.slot DESC ${detail ? "LIMIT 1" : ""}`,
      task.bot_id, ...(group ? [group.group_id] : main ? [] : [task.conversation_id]),
      ...(detail ? [String(args.dispatchId || args.key)] : []), ...(summary ? [at - 30 * 60_000] : []));
    if (args.dispatchId && args.key && rows[0]?.session_key !== args.key) throw new Error("单号与会话不匹配或不可见");
    const { collaborations } = collaborationSnapshot(this.store, this.hub, this.teams, rows, at, true);
    return collaborations.map((card, i) => ({ card, source: String(rows[i].source) })).sort((a,b) => priority(a.card) - priority(b.card));
  }

  private offline(member: Member) {
    const device = parseCliKey(member.sessionKey)?.deviceId;
    return !!device && !this.hub.isDeviceOnline(device);
  }

  summary(taskId: string, at = Date.now()) {
    const snapshots = this.snapshots(taskId, {}, at, true);
    const open = snapshots.filter(s => s.card.endedAt === null);
    const selected = [...open.slice(0, 3), ...snapshots.filter(s => s.card.endedAt !== null).slice(0, 1)];
    const more = open.length > 3 ? `另有 ${open.length - 3} 单进行中，用 cli.status 查` : "";
    const limit = 640 - (more ? JSON.stringify(more).length + 1 : 0);
    const lines: string[] = [];
    for (const { card, source } of selected) {
      const m = current(card);
      const progress = card.steps?.findLast(s => s.member === m.name);
      const phase = m.reviewRound ? `审查第${m.reviewRound}轮` : `第${m.round}轮`;
      const waiting = card.question ? dispatchText(card.question, REVIEW_QUESTION_MAX)
        : card.requests.length ? `等用户${card.requests.length}项` : activity(m);
      const head = `${card.id} ${source}${dispatchText(card.title, 24)} ${state(card)} ${this.offline(m) || this.offline(card.members[0]) ? "离线 " : ""}${ago(m, at)} ${m.engine} ${phase}${progress?.label ?? roles[m.status]}`;
      const remaining = selected.length - lines.length;
      const budget = Math.floor((limit - JSON.stringify(lines).length) / remaining) - 3;
      const text = Array.from(waiting ? `${head} ${waiting}` : head).slice(0, budget);
      while (text.length && JSON.stringify(text.join("")).length > budget + 2) text.pop();
      lines.push(text.join(""));
    }
    if (more) lines.push(more);
    return lines;
  }

  read(taskId: string, args: Record<string, unknown>, at = Date.now()) {
    const snapshots = this.snapshots(taskId, args, at);
    const detail = !!(args.dispatchId || args.key);
    const result = { dispatches: [] as object[], truncated: snapshots.length > 5 };
    for (const { card, source } of snapshots.slice(0, 5)) {
      const focus = current(card);
      const members = detail ? card.members.slice(0, 8) : [focus];
      if (members.length < card.members.length) result.truncated = true;
      const conclusion = card.endedAt && activity(card.members[0]);
      const entry = {
        dispatchId: card.id, key: card.members[0].sessionKey, title: dispatchText(card.title, DISPATCH_TITLE_MAX), ...(source && { source }),
        status: state(card), startedAt: card.createdAt,
        ...(this.offline(card.members[0]) && { leadOffline: true }),
        ...(card.question && { question: dispatchText(card.question, REVIEW_QUESTION_MAX) }),
        ...(card.options?.length && { options: card.options.map(o => dispatchText(o.label, 40)) }),
        requests: card.requests.reduce<Record<string, number>>((counts, r) => {
          counts[r.kind] = (counts[r.kind] ?? 0) + 1;
          return counts;
        }, {}),
        ...(card.next && { next: line(card.next) }), changes: card.changes,
        ...(conclusion && { conclusion }),
        memberCount: card.members.length,
        members: members.map(m => {
          const recent = activity(m);
          return {
            name: line(m.name), role: line(m.role), engine: m.engine, status: roles[m.status], round: m.round,
            ...(recent && { activity: recent }), seen: ago(m, at), ...(this.offline(m) && { offline: true }),
            ...(m.phase && { reviewPhase: m.phase, reviewRound: m.reviewRound, reviewRounds: m.reviewRounds }),
            ...(m.findings !== undefined && { lastReportedFindings: m.findings }),
          };
        }),
      };
      result.dispatches.push(entry);
      while (entry.members.length > 1 && JSON.stringify(result).length > 2500) {
        result.truncated = true;
        entry.members.pop();
      }
      if (JSON.stringify(result).length > 2500) {
        result.dispatches.pop();
        // Escaped quotes can double a full-length question. Keep it accessible
        // even when the last member would crowd it out of a single result.
        if (!result.dispatches.length && entry.question) {
          const { dispatchId, key, title, status, question, options, memberCount } = entry;
          result.dispatches.push({ dispatchId, key, title, status, question, options, memberCount, members: [] });
        }
        result.truncated = true;
        break;
      }
    }
    return result;
  }
}
