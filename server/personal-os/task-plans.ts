// NexBot task plans (docs/plans/2026-12-16-tone-ui-redesign.md §4.2). Before multi-step work with
// effects, the assistant proposes the whole plan with plan.propose. That call always needs the
// user's approval, which binds to these exact steps like any approval binds to its call. Approving
// covers the plan's steps (user decision 2026-12-17): while it runs, the deletions that otherwise ask
// under the standard approval mode go ahead without their own card (PLAN_COVERED_ACTIONS); a secret
// sent to a site it is not registered for still asks. While it works the assistant re-sends the same
// steps through plan.update, marking the finished ones done. A plan is folded from those tool calls;
// nothing else is stored.
import { optionalText, text, type CoreStore, type Row } from "./store.ts";

export const PLAN_LIMITS = { minSteps: 2, maxSteps: 8, title: 60, step: 160, note: 80, summary: 160 } as const;

type StepArg = { text: string; done: boolean };
export interface PlanStep { title: string; detail?: string }
/** A step as shown: `note` is the result recorded when it was finished, e.g. 4 人都有空. */
export type PlanStepState = "todo" | "running" | "done" | "failed" | "stopped";
export interface TaskPlan {
  taskId: string;
  botId: string;
  callId: string;
  title: string;
  /** What will not happen before approval, e.g. 批准前不会改动日历. */
  note?: string;
  status: "waiting" | "running" | "done" | "stopped" | "rejected" | "failed";
  steps: (PlanStep & { state: PlanStepState; note?: string })[];
  summary?: string;
  approvalId?: string;
  argumentHash?: string;
  startedAt: number;
  endedAt?: number;
}

function stepArgs(value: unknown): StepArg[] {
  if (!Array.isArray(value) || value.length < PLAN_LIMITS.minSteps || value.length > PLAN_LIMITS.maxSteps) {
    throw new Error(`计划需要 ${PLAN_LIMITS.minSteps}–${PLAN_LIMITS.maxSteps} 步，每步为 {text, done}`);
  }
  return value.map((entry) => {
    const row = entry && typeof entry === "object" && !Array.isArray(entry) ? entry as Record<string, unknown> : {};
    if (typeof row.text !== "string" || !row.text.trim() || row.text.length > PLAN_LIMITS.step) throw new Error(`每一步都要写清楚，不超过 ${PLAN_LIMITS.step} 字`);
    if (typeof row.done !== "boolean") throw new Error("每一步都要带 done（true 或 false）");
    return { text: row.text, done: row.done };
  });
}

/** The first line names the step; an optional second line carries its key parameters. */
export function planStep(value: string): PlanStep {
  const [title = "", ...rest] = value.trim().split(/\r?\n/);
  const detail = rest.join(" ").trim();
  return { title: title.trim(), ...(detail ? { detail } : {}) };
}

export function validatePlanProposal(args: Record<string, unknown>) {
  text(args.title, PLAN_LIMITS.title);
  if (stepArgs(args.steps).some((step) => step.done)) throw new Error("提出计划时，所有步骤的 done 都应为 false");
  optionalText(args.note, PLAN_LIMITS.note);
}

export function validatePlanUpdate(args: Record<string, unknown>) {
  stepArgs(args.steps);
  optionalText(args.note, PLAN_LIMITS.note);
  optionalText(args.summary, PLAN_LIMITS.summary);
}

/** The plan approved in this task, which plan.update must follow step for step. */
export function checkPlanUpdate(store: CoreStore, taskId: string, args: Record<string, unknown>) {
  const proposal = store.get(`SELECT arguments_json FROM tool_calls WHERE task_id=? AND tool_name='plan.propose' AND status='succeeded'
    ORDER BY created_at DESC, rowid DESC LIMIT 1`, taskId);
  if (!proposal) throw new Error("这项任务还没有已批准的计划；先用 plan.propose 提出计划并等待批准。");
  const approved = stepArgs(JSON.parse(String(proposal.arguments_json)).steps).map((step) => planStep(step.text).title);
  const reported = stepArgs(args.steps);
  if (reported.length !== approved.length || reported.some((step, index) => planStep(step.text).title !== approved[index])) {
    throw new Error("步骤与已批准的计划不一致。plan.update 要原样传回已批准的步骤，只改 done；需要增减或改动步骤时，重新用 plan.propose 提出。");
  }
  const done = reported.filter((step) => step.done).length;
  return { ok: true, done, total: reported.length };
}

/** Actions that ask only under the standard approval mode; an approved, running plan covers them. */
export const PLAN_COVERED_ACTIONS: ReadonlySet<string> = new Set(["secret.delete", "skill.delete"]);

type PlanStore = Pick<CoreStore, "get">;

/**
 * The call id of this task's approved plan while it runs: the task's latest proposal was approved,
 * and no update since then finished it (a summary, or every step done). A newer proposal, approved
 * or not, replaces the old plan.
 */
export function runningPlan(store: PlanStore, taskId: string): string | undefined {
  const proposal = store.get(`SELECT id,status,created_at,rowid seq FROM tool_calls WHERE task_id=? AND tool_name='plan.propose'
    ORDER BY created_at DESC, rowid DESC LIMIT 1`, taskId);
  if (!proposal || proposal.status !== "succeeded") return undefined;
  const update = store.get(`SELECT arguments_json FROM tool_calls WHERE task_id=? AND tool_name='plan.update' AND status='succeeded'
    AND (created_at>? OR (created_at=? AND rowid>?)) ORDER BY created_at DESC, rowid DESC LIMIT 1`,
    taskId, proposal.created_at, proposal.created_at, proposal.seq);
  const args = update ? parse(update.arguments_json) : undefined;
  const steps = Array.isArray(args?.steps) ? args.steps as unknown[] : [];
  const summarized = typeof args?.summary === "string" && args.summary.trim() !== "";
  const allDone = steps.length > 0 && steps.every((step) => !!step && typeof step === "object" && (step as Partial<StepArg>).done === true);
  return summarized || allDone ? undefined : String(proposal.id);
}

/** The running plan that lets this call go ahead without its own approval, if any. */
export function planCoverage(store: PlanStore, taskId: string, action: string, check: { approvalRequired: boolean; secretOriginMismatch: boolean }) {
  if (!check.approvalRequired || check.secretOriginMismatch || !PLAN_COVERED_ACTIONS.has(action)) return undefined;
  return runningPlan(store, taskId);
}

function parse(json: unknown): Record<string, unknown> | undefined {
  try {
    const value = JSON.parse(String(json));
    return value && typeof value === "object" && !Array.isArray(value) ? value : undefined;
  } catch { return undefined; }
}

/** The latest plan of each task, folded from its plan.propose call and the updates after it. */
export function taskPlans(store: CoreStore, tasks: readonly Row[]): TaskPlan[] {
  const byId = new Map(tasks.map((task) => [String(task.id), task]));
  if (!byId.size) return [];
  const ids = [...byId.keys()];
  const calls = store.all(`SELECT c.id,c.task_id,c.bot_id,c.tool_name,c.arguments_json,c.status,c.created_at,
      a.id approval_id,a.argument_hash,a.decided_at
    FROM tool_calls c LEFT JOIN approvals a ON a.tool_call_id=c.id
    WHERE c.task_id IN (${ids.map(() => "?").join(",")}) AND c.tool_name IN ('plan.propose','plan.update') AND c.retention_stage<2
    ORDER BY c.created_at,c.rowid`, ...ids);
  const plans = new Map<string, TaskPlan>();
  for (const call of calls) {
    const taskId = String(call.task_id), args = parse(call.arguments_json);
    if (!args || !Array.isArray(args.steps)) continue;
    if (call.tool_name === "plan.propose") {
      // A proposal refused before it reached the user (e.g. outside the app) never became a plan.
      const status = call.status === "awaiting_approval" ? "waiting" : call.status === "rejected" ? "rejected"
        : call.status === "cancelled" ? "stopped" : call.status === "failed" ? undefined : "running";
      if (!status) { plans.delete(taskId); continue; }
      plans.set(taskId, {
        taskId, botId: String(call.bot_id), callId: String(call.id), title: String(args.title ?? ""),
        ...(typeof args.note === "string" && args.note.trim() ? { note: args.note.trim() } : {}),
        status, steps: (args.steps as StepArg[]).map((step) => ({ ...planStep(String(step.text)), state: "todo" as PlanStepState })),
        ...(status === "waiting" && call.approval_id ? { approvalId: String(call.approval_id), argumentHash: String(call.argument_hash) } : {}),
        startedAt: Number(call.decided_at ?? call.created_at),
      });
    } else if (call.status === "succeeded") {
      const plan = plans.get(taskId);
      if (!plan || plan.status !== "running") continue;
      // The note belongs to the step this update finished.
      let finished = -1;
      (args.steps as StepArg[]).forEach((step, index) => {
        const shown = plan.steps[index];
        if (!shown) return;
        if (step.done && shown.state !== "done") finished = index;
        shown.state = step.done ? "done" : "todo";
      });
      if (finished >= 0 && typeof args.note === "string" && args.note.trim()) plan.steps[finished].note = args.note.trim();
      if (typeof args.summary === "string" && args.summary.trim()) plan.summary = args.summary.trim();
    }
  }
  for (const plan of plans.values()) {
    const task = byId.get(plan.taskId)!;
    const ended = task.ended_at != null;
    if (ended) plan.endedAt = Number(task.ended_at);
    if (plan.status !== "running") continue;
    const next = plan.steps.findIndex((step) => step.state !== "done");
    if (!ended) {
      if (next >= 0) plan.steps[next].state = "running";
      continue;
    }
    // Stopping cancels what is left; a failure marks the step it happened in.
    plan.status = task.status === "cancelled" ? "stopped" : task.status === "failed" ? "failed" : "done";
    if (plan.status === "done" || next < 0) continue;
    plan.steps.forEach((step, index) => {
      if (step.state !== "done") step.state = plan.status === "failed" && index === next ? "failed" : "stopped";
    });
  }
  return [...plans.values()];
}
