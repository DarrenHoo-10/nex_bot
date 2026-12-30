import { createHash } from "node:crypto";
import { isCliEngine, isCliEffort, isCliModel, type CliEngine, type CliGitInfo } from "../../../shared/cli-agents.ts";
import { formatGitChanges, type CliTeamFinding, type CliTeamPhase } from "../../../shared/cli-team.ts";
import type { CoreStore, Row } from "../store.ts";
import { SUPPORTED_TEAM_ENGINES } from "./device-target.ts";
import { gitChanges } from "./hub.ts";

export interface ReviewSpec {
  engine: CliEngine;
  model?: string;
  effort?: string;
  rounds: number;
}

export function reviewSpec(args: Record<string, unknown>): ReviewSpec | undefined {
  const { review, reviewModel, reviewEffort, reviewRounds } = args;
  if ([review, reviewModel, reviewEffort, reviewRounds].every(v => v === undefined)) return;
  if (!isCliEngine(review) || !(SUPPORTED_TEAM_ENGINES as readonly string[]).includes(review)) {
    throw new Error("请用 --review 指定审查 Agent（claude、codex、agy）");
  }
  if (reviewModel !== undefined && !isCliModel(reviewModel)) throw new Error("--review-model 无效");
  if (reviewEffort !== undefined && !isCliEffort(review, reviewEffort)) throw new Error("--review-effort 无效");
  const rounds = reviewRounds === undefined ? 3 : reviewRounds;
  if (typeof rounds !== "number" || !Number.isInteger(rounds) || rounds < 1 || rounds > 5) {
    throw new Error("--review-rounds 须为 1–5 的整数");
  }
  return { engine: review, model: reviewModel, effort: reviewEffort, rounds };
}

export function reviewFor(store: CoreStore, worker: string): Row | undefined {
  return store.get("SELECT * FROM cli_team_reviews WHERE implementer=? OR reviewer=?", worker, worker);
}

/** The only dependency predicate, used by registration, live DAG transitions and recovery. */
export function acceptance(store: CoreStore, worker: string): CliTeamPhase {
  const task = store.get(`SELECT w.status AS worker_status, t.status FROM cli_team_workers w
    LEFT JOIN cli_team_tasks t ON t.worker_id=w.id WHERE w.id=? ORDER BY t.rowid DESC LIMIT 1`, worker);
  const gate = reviewFor(store, worker);
  if (gate) return gate.phase as CliTeamPhase;
  if (task?.worker_status === "failed") return "failed";
  // Closing a worker after it delivered does not take its result back.
  if (task?.status === "succeeded") return "accepted";
  if (task?.worker_status === "stopped") return "cancelled";
  // Ungated tasks, including rows predating migration 131, settle in a single step.
  switch (task?.status) {
    case "failed":
    case "blocked": return "failed";
    case "cancelled": return "cancelled";
    case "running": return "implementing";
    default: return "waiting";
  }
}

export function terminal(gate: Row): boolean {
  return ["accepted", "failed", "cancelled"].includes(String(gate.phase));
}

export function assignmentHint(gate: Row, workerId: string, assignmentId: string): string {
  return [
    `本次指派编号 ${assignmentId}。汇报、提问与升级均使用这个编号：nex report --assignment ${assignmentId} --outcome succeeded --brief "<简报>"（MCP nex_report 传 assignmentId）；提问或升级阻塞用 nex ask --assignment ${assignmentId} --text "..." / nex escalate --assignment ${assignmentId} --file <路径>。`,
    gate.reviewer === workerId
      ? "完成审查必须加 --verdict pass（无问题）或 --verdict fail（必须用 --findings 附 JSON 数组，逐项给出 file、issue、severity，可含 line）。无法审查用 --outcome failed。"
      : "汇报前停止全部写入和后台写入任务。无法完成用 --outcome failed。",
    "汇报后立即结束本轮。",
  ].join("\n");
}

export function validVerdict(args: Record<string, unknown>, findings: CliTeamFinding[]): boolean {
  const raw = args.findings;
  if (args.verdict === "pass") return raw === undefined || (Array.isArray(raw) && raw.length === 0);
  return args.verdict === "fail" && Array.isArray(raw) && raw.length > 0 && raw.length === findings.length
    && raw.every((f, i) => (f.line === undefined || f.line === findings[i].line)
      && (f.severity === undefined || (typeof f.severity === "string" && /^(p[0-3]|critical|high|medium|low)$/i.test(f.severity))));
}

export function reviewSnapshot(info: CliGitInfo, worker: Row) {
  const changes = gitChanges(info);
  const version = {
    cwd: worker.cwd, base: worker.base_ref, head: info.head, changes,
    fingerprint: info.fingerprint ?? createHash("sha256").update(JSON.stringify([info.head, info.files, changes])).digest("hex"),
  };
  return {
    json: JSON.stringify(version),
    text: [
      `目录：${worker.cwd}，基线提交：${worker.base_ref || "不可用"}，被审提交：${info.head || "不可用"}。`,
      `改动统计：${changes ? formatGitChanges(changes) : "不可用"}。版本标记：${version.fingerprint.slice(0, 16)}。`,
      ...(!info.fingerprint ? ["缺少完整内容指纹，无法排除外部改动，请核对实际目录。"] : []),
    ].join("\n"),
  };
}

export function findingList(findings: CliTeamFinding[] | undefined): string {
  return (findings ?? []).map(f => `- [${f.severity}] ${f.file}${f.line ? ":" + f.line : ""} ${f.issue}`).join("\n");
}
