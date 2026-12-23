import { BOT_TEAM_LEAD_ROLE, type BotCollaboration, type BotCollaborationList, type BotCollaborationMember } from "../../../shared/bot-collaboration.ts";
import { parseCliKey, type CliSessionKey, type CliSessionView } from "../../../shared/cli-agents.ts";
import { isRunLive, isWorkerLive, type CliTeamRunStatus, type CliTeamWorkerStats } from "../../../shared/cli-team.ts";
import { activityLabel } from "../cli-conversation.ts";
import type { CoreStore, Row } from "../store.ts";
import { boardUserActions, decryptBoardText, dispatchOverview } from "./board.ts";
import { cwdKey } from "./bot-links.ts";
import { isDirectoryTrust, type CliAgentHub } from "./hub.ts";
import type { CliAgentTeamScheduler } from "./team.ts";

type Changes = NonNullable<CliTeamWorkerStats["changes"]>;
type Sample = { at: number; changes: Changes };

/** A status line may come from an untrusted report. Drop code, links, paths and shell commands
 * before clipping, including when the fallback is the Bot's own task title. */
function plainLine(raw?: string, title = false): string {
  if (!raw) return "";
  const text = raw.slice(0, 4000)
    .replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, " ")
    .replace(/`[^`\n]*(?:`|$)/gm, " ")
    .replace(/!?\[([^\]\n]*)\]\([^)\n]*\)/g, "$1")
    .replace(/<[^>\n]+>/g, " ")
    .replace(/^\s*(?:#{1,6}|>+|[-+*]|\d+[.)])\s+/gm, "")
    .replace(/^\s*(?:[$%] |PS [^>]*>).*$/gmi, "")
    .replace(/\b(?:git|nex|bash|sh|zsh|cmd|powershell|node|python3?|npm|pnpm|yarn|npx|bun|cargo|go|tsc|vitest|oxlint|make|curl|sudo|cd|ls|cat|rg|grep|rm|echo|ssh|xcodebuild|swift|gradlew)\s+[^，。；！？\n]*/gi, " ")
    .replace(/[^\s，。；、！？（）【】"'<>]+/g, word => /[\\/]/.test(word) ? " " : word)
    .replace(/(?:^|\s)--?[\w-]+(?:=\S+)?/g, " ")
    .replace(/[*_~#`>|[\]]|（\s*）|\(\s*\)/g, "")
    .split(/[。！？\r\n]+/);
  for (const part of text) {
    const line = part.replace(/[\s\p{Cc}]+/gu, " ").trim();
    if (!line || /^[\p{P}]/u.test(line) || /\s[,，；;、：:！!?？.]|\p{P}\s*\p{P}/u.test(line)) continue;
    const clipped = Array.from(line).slice(0, 60).join("").replace(/[\p{P}\s]+$/u, "");
    if ((clipped.match(/[\p{L}\p{N}]/gu)?.length ?? 0) >= (title ? 1 : 3)) return clipped;
  }
  return "";
}

function activity(hub: CliAgentHub, session: CliSessionView | undefined, summary: string | undefined, title: string, fallback: string) {
  const report = plainLine(summary);
  if (report) return report;
  if (session?.state === "running") {
    // Read only the local tail. A previous turn or a tool's input/output is never a status line.
    for (const item of hub.recentItems(session.key, 8)) {
      if (item.turnInfo && item.turnInfo.state !== "running") break;
      const label = item.turnInfo?.activity || (item.kind === "tool" && item.status === "running" ? activityLabel(item) : "");
      const line = plainLine(label.replace(/^(正在读取|正在修改) .+$/, "$1文件"));
      if (line) return line;
      if (item.kind === "turn" || item.kind === "user" || item.turnInfo) break;
    }
  }
  return plainLine(title, true) || fallback;
}

function leadStatus(status: BotCollaboration["status"], reason: unknown, waiting: boolean): BotCollaborationMember["status"] {
  if (status === "cancelled") return "stopped";
  if (status === "reviewing" && reason === "error") return "failed";
  if (waiting || status === "needs_user") return "waiting";
  if (status === "running") return "running";
  if (status === "reviewing" && reason === "interrupted") return "stopped";
  return "reported";
}

function totalChanges(samples: Map<string, Sample>): BotCollaboration["changes"] {
  if (!samples.size) return null;
  const total = { files: 0, additions: 0, deletions: 0 };
  for (const { changes: snapshot } of samples.values()) {
    total.files += snapshot.files + (snapshot.committed?.files ?? 0);
    total.additions += snapshot.added + (snapshot.committed?.added ?? 0);
    total.deletions += snapshot.removed + (snapshot.committed?.removed ?? 0);
  }
  return total;
}

/** Every Bot's open work, for the contact list, and the finished work of the chat on screen. */
function dispatchRows(store: CoreStore, botId?: string): Row[] {
  const read = (ended: boolean) => store.all(
    `SELECT d.id,d.bot_id,d.session_key,d.title,d.status,d.rework_count,d.question,d.result_text,d.result_reason,d.git_changes_json,
            d.created_at,d.updated_at
     FROM bot_cli_dispatches d JOIN bots b ON b.id=d.bot_id
     WHERE b.workspace_id=? AND b.owner_user_id=? ${ended && botId ? "AND d.bot_id=?" : ""}
       AND d.status IN ${ended ? "('accepted','cancelled')" : "('running','reviewing','needs_user')"}
     ORDER BY d.updated_at DESC,d.rowid DESC ${ended ? "LIMIT 20" : ""}`,
    store.workspace, store.owner, ...(ended && botId ? [botId] : []),
  );
  return [...read(false), ...read(true)];
}

/** Only explicit links in the selected dispatches. No reverse lookup by lead or inferred time window. */
function linkedWorkers(store: CoreStore, ids: string[]) {
  const rows = store.all(
    `SELECT d.id AS dispatch_id,r.status AS run_status,r.cwd AS lead_cwd,
            CASE WHEN json_extract(link.value,'$.round')=d.rework_count THEN r.summary END AS run_summary,w.*
     FROM json_each(?) selected
     JOIN bot_cli_dispatches d ON d.id=selected.value
     JOIN json_each(d.team_runs_json) link
     JOIN cli_team_runs r ON r.id=json_extract(link.value,'$.id') AND r.lead_key=d.session_key
     LEFT JOIN cli_team_workers w ON w.run_id=r.id
     ORDER BY d.id,link.key,w.created_at,w.rowid`,
    JSON.stringify(ids),
  );
  const groups = new Map<string, Row[]>();
  for (const row of rows) {
    const id = String(row.dispatch_id);
    const workers = groups.get(id) ?? [];
    workers.push(row);
    groups.set(id, workers);
  }
  return groups;
}

/** One local snapshot, independent of device availability. The scheduler does one indexed task
 * lookup per worker, sharing its status, follow-up, findings and cached Git projection with nex. */
export function readBotCollaborations(
  store: CoreStore, hub: CliAgentHub, teams: CliAgentTeamScheduler, botId?: string, at = Date.now(),
): BotCollaborationList {
  const rows = dispatchRows(store, botId);
  if (!rows.length) return { collaborations: [] };
  const groups = linkedWorkers(store, rows.map(row => String(row.id)));
  const liveKeys = new Set<string>();
  for (const row of rows) {
    if (row.status === "accepted" || row.status === "cancelled") continue;
    liveKeys.add(String(row.session_key));
    for (const w of groups.get(String(row.id)) ?? []) {
      if (w.session_key && isRunLive(w.run_status as CliTeamRunStatus)) liveKeys.add(String(w.session_key));
    }
  }
  const sessions = hub.sessionsByKey([...liveKeys]);
  const listed = new Set<string>(sessions.map(session => session.key));
  for (const key of liveKeys) if (!listed.has(key)) sessions.push(...(hub.startingSession?.(key) ? [hub.startingSession(key)!] : []));
  const { eligible, requests, waitingWithoutCard } = boardUserActions(store, hub, sessions, at);
  const byKey = hub.requestsByKey(requests.filter(request =>
    eligible.get(request.key)?.session.state !== "stopped" || !isDirectoryTrust(request)));

  const collaborations = rows.map((row): BotCollaboration => {
    const d = dispatchOverview(row);
    const lead = parseCliKey(d.sessionKey)!;
    const ended = d.status === "accepted" || d.status === "cancelled";
    const session = ended ? undefined : eligible.get(d.sessionKey)?.session;
    const waiting = !!session && (byKey.has(d.sessionKey) || waitingWithoutCard(session));
    const members = new Map<string, BotCollaborationMember>();
    const currentKeys = new Set<CliSessionKey>();
    if (session) currentKeys.add(session.key);
    const samples = new Map<string, Sample>();
    const workers = groups.get(d.id) ?? [];
    for (const w of workers) {
      if (!w.id) continue;
      const live = !ended && isRunLive(w.run_status as CliTeamRunStatus);
      const current = live ? eligible.get(w.session_key as CliSessionKey)?.session : undefined;
      const { worker, round, findings, sampledAt } = teams.dispatchWorkerView(w, d.id, {
        session: current, pending: current && byKey.get(current.key)?.[0], waiting: !!current && waitingWithoutCard(current),
      });
      // A replaced reviewer hands its place on the card to its successor.
      if (worker.unused || w.review_replaced_by) continue;
      if (worker.stats?.changes) {
        const key = `${worker.deviceId}:${cwdKey(worker.cwd)}`;
        if (sampledAt >= (samples.get(key)?.at ?? 0)) samples.set(key, { at: sampledAt, changes: worker.stats.changes });
      }
      const active = isWorkerLive(worker.status);
      const task = worker.phase === "fixing" ? "按意见修改"
        : worker.phase === "reviewing" && (worker.reviewRound ?? round) > 1 ? "复查修改"
        : worker.title;
      // Replacing an existing Map value keeps its original join position.
      members.set(worker.name, {
        name: worker.name, lead: false, engine: worker.engine, role: worker.role || "工人", sessionKey: worker.sessionKey,
        ...(worker.phase && { phase: worker.phase, reviewRound: worker.reviewRound, reviewRounds: worker.reviewRounds, reviewIssues: worker.reviewIssues }),
        status: worker.status, round, ...(findings !== undefined && { findings }),
        activity: activity(hub, current, active ? undefined : worker.summary, active ? task : worker.title, "协作任务"),
      });
      if (current) currentKeys.add(current.key);
    }
    // On collection the lead has the dispatch baseline. Prefer it over the shared directory's worker samples.
    if (row.git_changes_json) {
      const directory = String(workers.at(-1)?.lead_cwd ?? session?.cwd ?? "");
      const key = `${lead.deviceId}:${cwdKey(directory)}`;
      if (d.status !== "running" || !samples.has(key)) samples.set(key, { at: d.updatedAt, changes: JSON.parse(String(row.git_changes_json)) });
    }
    const result = d.status === "running" ? undefined : row.result_text ? String(row.result_text)
      : decryptBoardText(store, workers.at(-1)?.run_summary);
    const leadMember: BotCollaborationMember = {
      name: "lead", lead: true, role: BOT_TEAM_LEAD_ROLE, engine: lead.engine, sessionKey: d.sessionKey,
      status: leadStatus(d.status, row.result_reason, waiting),
      round: d.reworkCount + 1,
      activity: activity(hub, session, result, d.title, "核对协作结果"),
    };
    const pending = [...currentKeys].flatMap(key => byKey.get(key) ?? [])
      .sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id));
    return {
      id: d.id, botId: d.botId, title: d.title, status: d.status, lead: { type: "session", sessionKey: d.sessionKey },
      members: [leadMember, ...members.values()], requests: pending, question: d.question ?? null,
      changes: totalChanges(samples), createdAt: d.createdAt, endedAt: ended ? d.updatedAt : null,
    };
  });
  return { collaborations };
}
