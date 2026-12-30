import { shotsView } from "./dispatch-shots.ts";
import { dispatchRelay, relayData } from "./dispatch-relay.ts";
import { decisionColumns, decisionView } from "./dispatch-decision.ts";
import { dispatchText, plainLine } from "./progress-line.ts";
import { DISPATCH_TITLE_MAX } from "./tool-args.ts";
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

function activity(tails: ReturnType<CliAgentHub["recentItemsByKey"]>, session: CliSessionView | undefined, summary: string | undefined) {
  const report = plainLine(summary);
  if (report) return report;
  if (session?.state === "running") {
    // Read only the local tail. A previous turn or a tool's input/output is never a status line.
    for (const item of tails.get(session.key) ?? []) {
      if (item.turnInfo && item.turnInfo.state !== "running") break;
      const label = item.turnInfo?.activity || (item.kind === "tool" && item.status === "running" ? activityLabel(item) : "");
      const line = plainLine(label.replace(/^(正在读取|正在修改) .+$/, "$1文件"));
      if (line) return line;
      if (item.kind === "turn" || item.kind === "user" || item.turnInfo) break;
    }
  }
  return "";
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
function dispatchRows(store: CoreStore, botId?: string, groupId?: string): Row[] {
  const read = (ended: boolean) => store.all(
    `SELECT d.id,d.bot_id,d.session_key,d.title,d.status,d.rework_count,d.question,d.result_text,d.result_reason,d.git_changes_json,d.shots_json,
            d.created_at,d.updated_at,d.sent_at,d.relay_json,d.result_at,${decisionColumns},d.group_id,d.group_message_id
     FROM bot_cli_dispatches d JOIN bots b ON b.id=d.bot_id
     WHERE b.workspace_id=? AND b.owner_user_id=? ${!ended ? "" : groupId ? "AND d.group_id=?" : botId ? "AND d.bot_id=?" : ""}
       AND (d.group_id IS NULL OR EXISTS (SELECT 1 FROM group_messages m WHERE m.id=d.group_message_id AND m.deleted_at IS NULL))
       AND d.status IN ${ended ? "('accepted','cancelled')" : "('running','reviewing','needs_user')"}
     ORDER BY d.updated_at DESC,d.rowid DESC ${ended ? "LIMIT 20" : ""}`,
    store.workspace, store.owner, ...(!ended ? [] : groupId ? [groupId] : botId ? [botId] : []),
  );
  return [...read(false), ...read(true)];
}

/** Only explicit links in the selected dispatches. No reverse lookup by lead or inferred time window. */
function linkedWorkers(store: CoreStore, ids: string[]) {
  const rows = store.all(
    `SELECT d.id AS dispatch_id,r.id AS linked_run,r.status AS run_status,r.cwd AS lead_cwd,
            g.phase,g.reviewer,g.implementer,g.round AS review_round,g.max_rounds,g.decision_id,
            json_extract(link.value,'$.round') AS link_round,
            CASE WHEN json_extract(link.value,'$.round')=d.rework_count THEN r.summary END AS run_summary,w.*
     FROM json_each(?) selected
     JOIN bot_cli_dispatches d ON d.id=selected.value
     JOIN json_each(d.team_runs_json) link
     JOIN cli_team_runs r ON r.id=json_extract(link.value,'$.id') AND r.lead_key=d.session_key
     LEFT JOIN cli_team_workers w ON w.run_id=r.id
     LEFT JOIN cli_team_reviews g ON g.run_id=r.id AND (g.reviewer=w.id OR g.implementer=w.id)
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

/** One local snapshot, independent of device availability. */
export function readBotCollaborations(
  store: CoreStore, hub: CliAgentHub, teams: CliAgentTeamScheduler, botId?: string, at = Date.now(), groupId?: string,
): BotCollaborationList {
  return collaborationSnapshot(store, hub, teams, dispatchRows(store, botId, groupId), at);
}

/** Callers must select authorized rows before joining any session or team data. */
export function collaborationSnapshot(
  store: CoreStore, hub: CliAgentHub, teams: CliAgentTeamScheduler, rows: Row[], at: number, observedOnly = false,
): BotCollaborationList {
  if (!rows.length) return { collaborations: [] };
  const groups = linkedWorkers(store, rows.map(row => String(row.id)));
  const relay = relayData(store, groups);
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
  const missing = [...liveKeys].filter(key => !listed.has(key));
  if (missing.length) sessions.push(...hub.startingSessions(missing));
  const observed = new Map(sessions.map(s => [s.key, s.lastActivityAt]));
  const tails = hub.recentItemsByKey(sessions.filter(s => s.online && s.state === "running").map(s => s.key), 8);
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
    let hasCurrentReport = false;
    for (const w of workers) {
      if (!w.id) continue;
      const live = !ended && isRunLive(w.run_status as CliTeamRunStatus);
      const current = live ? eligible.get(w.session_key as CliSessionKey)?.session : undefined;
      const taskRow = relay.tasks.get(String(w.id));
      const { worker, round, findings, sampledAt } = teams.dispatchWorkerView(w, d.id, {
        session: current, pending: current && byKey.get(current.key)?.[0], waiting: !!current && waitingWithoutCard(current),
        engaged: relay.engaged.has(String(w.id)), reviewerResult: relay.tasks.get(String(w.reviewer))?.result,
      }, taskRow);
      // Keep past participants for clickable history, but never show an unused reservation as work.
      if (worker.unused || (w.review_replaced_by && !taskRow?.assignment_id)) continue;
      if (w.link_round === d.reworkCount && (taskRow?.assignment_status === "reported" || taskRow?.status === "succeeded")) hasCurrentReport = true;
      const seenAt = Math.max(Number(w.progress_at ?? 0), Number(taskRow?.assignment_settled_at ?? 0), relay.seen.get(worker.id) ?? 0,
        live && worker.sessionKey ? observed.get(worker.sessionKey) || 0 : 0);
      if (worker.stats?.changes) {
        const key = `${worker.deviceId}:${cwdKey(worker.cwd)}`;
        if (sampledAt >= (samples.get(key)?.at ?? 0)) samples.set(key, { at: sampledAt, changes: worker.stats.changes });
      }
      // The scheduler fences the replaced session with a failed worker row.
      // A completed review remains a report, even if its verdict requested fixes.
      const replaced = !!w.review_replaced_by;
      const status = replaced && taskRow?.status !== "failed" && taskRow?.assignment_status !== "failed" ? "reported" : worker.status;
      const active = isWorkerLive(status);
      const task = worker.phase === "fixing" ? "按意见修改"
        : worker.phase === "reviewing" && (worker.reviewRound ?? round) > 1 ? "复查修改"
        : worker.title;
      // Replacing an existing Map value keeps its original join position.
      members.set(worker.name, {
        name: worker.name, lead: false, engine: worker.engine, role: worker.role || "工人", sessionKey: worker.sessionKey,
        runId: worker.runId,
        ...(worker.stop && { stop: worker.stop }),
        ...(worker.handedTo && { handedTo: worker.handedTo }),
        ...(worker.takenFrom && { takenFrom: worker.takenFrom }),
        ...(worker.canHandoff && { canHandoff: true }),
        ...(worker.phase && { phase: worker.phase, reviewRound: worker.reviewRound, reviewRounds: worker.reviewRounds, reviewIssues: worker.reviewIssues }),
        status, ...(replaced && { replaced: true }), round, ...(findings !== undefined && { findings }),
        ...(seenAt >= Number(w.created_at) && seenAt > 0 && { seenAt }),
        activity: activity(tails, current, active ? decryptBoardText(store, w.progress_note) : worker.summary)
          || (observedOnly ? "" : plainLine(active ? task : worker.title, true) || "协作任务"),
      });
      if (current && !replaced) currentKeys.add(current.key);
    }
    // On collection the lead has the dispatch baseline. Prefer it over the shared directory's worker samples.
    if (row.git_changes_json) {
      const directory = String(workers.at(-1)?.lead_cwd ?? session?.cwd ?? "");
      const key = `${lead.deviceId}:${cwdKey(directory)}`;
      if (d.status !== "running" || !samples.has(key)) samples.set(key, { at: d.updatedAt, changes: JSON.parse(String(row.git_changes_json)) });
    }
    const result = d.status === "running" ? undefined : row.result_text ? String(row.result_text)
      : decryptBoardText(store, workers.at(-1)?.run_summary);
    const seenAt = Math.max(Number(row.result_at ?? 0), ended ? 0 : observed.get(d.sessionKey) || 0);
    const leadMember: BotCollaborationMember = {
      name: "lead", lead: true, role: BOT_TEAM_LEAD_ROLE, engine: lead.engine, sessionKey: d.sessionKey,
      status: leadStatus(d.status, row.result_reason, waiting),
      round: d.reworkCount + 1,
      ...(seenAt >= d.createdAt && seenAt > 0 && { seenAt }),
      activity: activity(tails, session, result) || (observedOnly ? "" : dispatchText(d.title, DISPATCH_TITLE_MAX)),
    };
    const progress = dispatchRelay(store, relay, row, workers, leadMember, members);
    // Past rounds and reserved slots are not evidence that the lead is wrapping up.
    if (!observedOnly && !leadMember.activity && row.status === "running" && !waiting && hasCurrentReport
        && !progress.next && ![...members.values()].some(m => isWorkerLive(m.status) || m.phase === "needs_decision")) {
      leadMember.activity = "核对协作结果";
    }
    const pending = [...currentKeys].flatMap(key => byKey.get(key) ?? [])
      .sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id));
    return {
      ...(row.group_id && row.group_message_id ? { group: { id: String(row.group_id), messageId: String(row.group_message_id) } } : {}),
      id: d.id, botId: d.botId, title: d.title, status: d.status, lead: { type: "session", sessionKey: d.sessionKey },
      members: [leadMember, ...members.values()], requests: pending, question: d.question ?? null, ...decisionView(row),
      ...progress,
      ...shotsView(row.shots_json, Number(row.sent_at)),
      changes: totalChanges(samples), createdAt: d.createdAt, endedAt: ended ? d.updatedAt : null,
    };
  });
  return { collaborations };
}
