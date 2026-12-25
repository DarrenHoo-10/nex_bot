import type { BotCollaborationMember as Member, BotCollaborationStep as Step } from "../../../shared/bot-collaboration.ts";
import { isRunLive, type CliTeamRunStatus } from "../../../shared/cli-team.ts";
import type { CoreStore, Row } from "../store.ts";
import { decryptBoardText } from "./board.ts";
import { dispatchText, plainLine } from "./progress-line.ts";

/** One batch per table, irrespective of the number of members or rounds. Keep the
 * same precedence as workerTask: an open assignment wins, then newest task/attempt. */
export function relayData(store: CoreStore, groups: Map<string, Row[]>) {
  const runs = JSON.stringify([...new Set([...groups.values()].flat().map(w => w.linked_run))]);
  const tasks = new Map<string, Row>();
  const assignments = new Map<string, Row[]>();
  const engaged = new Set<string>();
  const decisions = new Map<string, Row[]>();
  const reports = new Map<string, Row>();
  const seen = new Map<string, number>();
  for (const row of store.all(`SELECT t.id,t.worker_id,t.role,t.title,t.status,t.rounds,t.result,
      a.id assignment_id,a.status assignment_status,a.created_at assignment_created_at,a.updated_at assignment_updated_at,
      a.settled_at assignment_settled_at,a.review_result,a.followup_spec IS NOT NULL followup
    FROM cli_team_tasks t LEFT JOIN cli_team_dispatches a ON a.task_id=t.id AND a.worker_id=t.worker_id
    WHERE t.run_id IN (SELECT value FROM json_each(?))
    ORDER BY CASE WHEN a.status IN ('starting','running','unknown') THEN 0 ELSE 1 END,t.rowid DESC,a.rowid DESC`, runs)) {
    const worker = String(row.worker_id);
    if (!tasks.has(worker)) tasks.set(worker, row);
    if (!row.assignment_id) continue;
    if (row.assignment_status === "reported") engaged.add(worker);
    const list = assignments.get(worker) ?? [];
    list.push(row);
    assignments.set(worker, list);
  }
  for (const mail of store.all(`SELECT id,run_id,sender,recipient,type,created_at,delivered_at,
      CASE WHEN type IN ('report','escalation') AND json_valid(payload_json) THEN payload_json END payload
    FROM cli_team_mail WHERE run_id IN (SELECT value FROM json_each(?)) ORDER BY run_id,seq`, runs)) {
    if (mail.delivered_at) engaged.add(String(mail.recipient).replace(/^worker:/, ""));
    const worker = String(mail.sender).replace(/^worker:/, "");
    if (String(mail.sender).startsWith("worker:")) {
      engaged.add(worker);
      seen.set(worker, Number(mail.created_at));
    }
    if (!mail.payload) continue;
    const payload = JSON.parse(String(mail.payload));
    if (!payload || typeof payload !== "object") continue;
    if (mail.type === "report") {
      // Older mail lacks an assignment ID. A lone report is unambiguous only with one reported attempt.
      const matches = assignments.get(worker)?.filter(a => a.assignment_status === "reported");
      const key = payload.assignmentId ?? (matches?.length === 1 && matches[0].assignment_id);
      if (key) reports.set(key, payload);
    } else if (mail.sender === "nex" && payload.assignmentId) {
      const run = String(mail.run_id);
      const list = decisions.get(run) ?? [];
      list.push({ ...mail, token: payload.assignmentId, decided: payload.decidedAt });
      decisions.set(run, list);
    }
  }
  return { tasks, assignments, engaged, decisions, reports, seen };
}

type Relay = ReturnType<typeof relayData>;

function reportFor(store: CoreStore, data: Relay, a: Row) {
  const result = decryptBoardText(store, a.review_result);
  if (result) {
    try { return JSON.parse(result) as Record<string, unknown>; } catch { /* older record */ }
  }
  return data.reports.get(String(a.assignment_id)) as Record<string, unknown> | undefined;
}

function finalLabel(state: Step["state"], active: string, done: string) {
  return state === "failed" ? "没做成" : state === "stopped" ? "已停" : state === "done" ? done : active;
}

export function dispatchRelay(store: CoreStore, data: Relay, row: Row, workers: Row[], lead: Member, members: Map<string, Member>) {
  const steps: Step[] = [];
  const ended = row.status === "accepted" || row.status === "cancelled";
  let next: string | undefined;
  for (const w of workers) {
    if (!w.id) continue;
    const key = String(w.id), member = String(w.name);
    const attempts = data.assignments.get(key) ?? [];
    const task = data.tasks.get(key);
    const role = String(w.role || task?.role || "");
    const reviewer = w.reviewer === w.id || !!w.review_replaced_by || /审查|复审|review/i.test(role);
    const coding = /实现|开发|编程|写代码|implement|coding/i.test(role) || (!role && w.title === "实现");
    const live = !ended && isRunLive(w.run_status as CliTeamRunStatus);
    if (live && !next && !w.review_replaced_by) {
      const planned = task?.status === "waiting" || task?.status === "ready";
      const reserved = w.reviewer === w.id && !attempts.length && w.status === "starting" && w.phase !== "needs_decision";
      if (planned || reserved) {
        const action = reviewer ? (Number(w.review_round) > 1 ? "复查" : "审查") : plainLine(String(task?.title || w.title), true);
        if (action) next = Array.from(`${dispatchText(member, 40)} ${action}`).slice(0, 40).join("");
      }
    }
    for (const a of attempts.toReversed()) {
      const report = reportFor(store, data, a);
      const open = ["starting", "running", "unknown"].includes(String(a.assignment_status));
      const state: Step["state"] = a.assignment_status === "failed" || report?.outcome === "failed"
        || (a === task && a.status === "failed" && !report) ? "failed"
        : a.assignment_status === "stopped" || (open && !live) ? "stopped"
        : !open ? "done" : members.get(member)?.status === "waiting" ? "waiting" : "active";
      const review = reviewer || report?.phase === "reviewing" || report?.cardKind === "review";
      const fix = !review && (report?.phase === "fixing" || (a.followup && w.implementer === w.id)
        || /^(修改|修复|fix)$/i.test(role));
      const repeat = !!a.followup || /复审|复查/.test(role) || Number(report?.round ?? w.review_round) > 1;
      const count = Array.isArray(report?.findings) && report.findings.length ? report.findings.length : Array.isArray(report?.findingCounts)
        ? report.findingCounts.reduce((n, entry) => n + Number(entry.count), 0) : 0;
      const active = review ? repeat ? "复查中" : "审查中" : fix ? "在改" : coding ? "在写" : "在做";
      const done = review ? count > 0 ? `提了 ${count} 处` : report?.verdict === "pass" ? "通过" : "审完了"
        : fix ? "改好了" : coding ? "写好了" : "做完了";
      steps.push({
        id: String(a.assignment_id), member, engine: w.engine as Step["engine"], kind: review ? "review" : fix ? "fix" : "work",
        state, label: finalLabel(state, active, done), startedAt: Number(a.assignment_created_at),
        endedAt: a.assignment_settled_at ? Number(a.assignment_settled_at) : null,
      });
    }
  }
  for (const run of new Set(workers.map(w => String(w.linked_run)))) {
    for (const decision of data.decisions.get(run) ?? []) {
      if (!decision.decided && !workers.some(w => w.decision_id === decision.token && w.phase === "needs_decision")) continue;
      const state = decision.decided ? "done" : ended ? "stopped" : "active";
      steps.push({ id: String(decision.id), member: "lead", engine: lead.engine, kind: "lead", state,
        label: finalLabel(state, "在定", "定了"), startedAt: Number(decision.created_at), endedAt: Number(decision.decided) || null });
    }
  }
  const reworks: { round: number; at: number; previous?: number; reason?: string }[] = JSON.parse(String(row.relay_json ?? "[]"));
  const solo = !steps.length && (row.status === "running" || !!row.result_at || ended);
  const rounds = [...(solo && (!row.rework_count || reworks[0]?.round === 1) ? [{ round: 0, at: Number(row.created_at) }] : []), ...reworks];
  for (const turn of rounds) {
    // A linked worker assignment already depicts the work of this rework round.
    if (turn.round && workers.some(w => w.link_round === turn.round && data.assignments.has(String(w.id)))) continue;
    const following = reworks.find(r => r.round === turn.round + 1);
    const result = following ? following.previous
      : row.status !== "running" && Number(row.result_at) >= Number(row.sent_at) ? row.result_at : null;
    const reason = following ? following.reason : row.result_reason;
    const state = result && reason === "error" ? "failed" : row.status === "cancelled" && !following || result && reason === "interrupted" ? "stopped"
      : following || result || row.status === "accepted" ? "done" : lead.status === "waiting" ? "waiting" : "active";
    const pair = turn.round ? ["在返工", "返工好了"] : ["在做", "做完了"];
    steps.push({ id: `${row.id}:${turn.round}`, member: "lead", engine: lead.engine, kind: turn.round ? "fix" : "work",
      state, label: finalLabel(state, pair[0], pair[1]), startedAt: turn.at, endedAt: Number(result) || (ended ? Number(row.updated_at) : null) });
  }
  steps.sort((a, b) => a.startedAt - b.startedAt);
  // A long-running peer can overlap several shorter steps in succession.
  const until = new Map<string, number>();
  for (const step of steps) {
    for (const [member, end] of until) {
      if (end <= step.startedAt) until.delete(member);
      else if (member !== step.member) step.parallel = true;
    }
    const end = step.endedAt ?? (step.state === "active" || step.state === "waiting" ? Infinity : 0);
    if (end > step.startedAt) until.set(step.member, Math.max(until.get(step.member) ?? 0, end));
  }
  return { steps: steps.slice(-40), ...(next && { next }) };
}
