// NexAgent's plan card (docs/plans/2026-12-16-tone-ui-redesign.md §4.1). The harness's own task
// list (TodoWrite, update_plan, TaskCreate), sub-agents and background jobs arrive with each turn in
// `turnInfo.plan`. While the turn runs the card stands in for the working row; once it ends the card
// folds into the reply footer as 「N 步」 and opens again in place.
import { useState, type ReactNode } from "react";
import { ListChecks } from "lucide-react";
import { unwrapPastedContent, type CliPlanRow, type CliTurnInfo, type CliTurnPlan } from "../../../shared/cli-agents";
import { formatElapsed, RollText, useElapsed } from "../ui/motion";
import { PlanCard, StepCounter, TaskRows, type PlanStepState, type PlanStepView, type TaskRowView } from "../ui/plan";
import type { ConversationTurn } from "./transcript";

export function hasTurnPlan(plan: CliTurnPlan | undefined): plan is CliTurnPlan {
  return !!plan && (plan.steps.length > 0 || plan.agents.length > 0 || plan.jobs.length > 0);
}

/** The task list has no title of its own: use the first line of the turn's request. */
export function turnPlanTitle(turn: ConversationTurn, fallback: string): string {
  const request = turn.blocks.find(block => block.kind === "user");
  const text = request?.kind === "user" ? unwrapPastedContent(request.item.text) : "";
  const line = text.split("\n").map(part => part.trim()).find(Boolean) ?? "";
  const chars = Array.from(line);
  if (!chars.length) return fallback;
  return chars.length > 40 ? chars.slice(0, 39).join("") + "…" : line;
}

function taskRows(plan: CliTurnPlan): TaskRowView[] {
  const state = (row: CliPlanRow) => row.state === "failed" ? "fail" as const : row.state === "running" ? "run" as const : "done" as const;
  return [
    ...plan.agents.map((row, index) => ({ key: `agent:${index}:${row.title}`, title: row.title, kind: "子代理", state: state(row) })),
    ...plan.jobs.map((row, index) => ({ key: `job:${index}:${row.title}`, title: row.title, kind: "后台任务", state: state(row) })),
  ];
}

const LIVE: Record<CliPlanRow["state"], PlanStepState> = { done: "done", running: "run", todo: "todo", failed: "fail" };

export function LiveTurnPlan({ plan, title, startedAt, activity, mark, onStop }: {
  plan: CliTurnPlan; title: string; startedAt: number; activity?: string; mark: ReactNode; onStop?(): Promise<unknown>;
}) {
  const timer = useElapsed(startedAt || undefined, true);
  const [stopping, setStopping] = useState(false);
  const running = plan.steps.findIndex(row => row.state === "running");
  const done = plan.steps.filter(row => row.state === "done").length;
  const current = running >= 0 ? running + 1 : Math.min(done + 1, plan.steps.length);
  const steps: PlanStepView[] = plan.steps.map((row, index) => ({
    key: `${index}:${row.title}`, title: row.title, state: LIVE[row.state],
    detail: index === running && activity ? <RollText text={activity}/> : undefined,
  }));
  const stop = onStop && (() => { setStopping(true); void onStop().catch(() => {}).finally(() => setStopping(false)); });
  return (
    <div className="cli-msg is-assistant na-turn-plan" data-testid="cli-turn-plan">
      {steps.length ? <PlanCard icon={<span className="plan-mark">{mark}</span>} title={title} timer={timer} status="运行中" steps={steps}
        footer={<>
          <StepCounter current={current} total={steps.length}/>
          {stop ? <button type="button" className="plan-stop" disabled={stopping} onClick={stop}><span className="sq" aria-hidden="true"/>{stopping ? "正在停止…" : "停止"}</button> : null}
        </>}/> : null}
      <TaskRows rows={taskRows(plan)}/>
    </div>
  );
}

/** A finished turn's plan, reopened from the reply footer. Nothing animates in again. */
export function SettledTurnPlan({ plan, title, info, mark }: { plan: CliTurnPlan; title: string; info: CliTurnInfo; mark: ReactNode }) {
  const interrupted = info.state === "aborted" || info.state === "failed";
  // A turn that ended leaves no step running: an interrupted one stopped there, a finished one
  // simply never ticked its last box.
  const settled = (row: CliPlanRow): PlanStepState => row.state === "running" ? (interrupted ? "stopped" : "todo") : LIVE[row.state];
  const steps = plan.steps.map((row, index) => ({ key: `${index}:${row.title}`, title: row.title, state: settled(row) }));
  const duration = info.endedAt && info.startedAt ? formatElapsed(info.endedAt - info.startedAt) : undefined;
  return (
    <div className="cli-msg is-assistant na-turn-plan is-settled">
      {steps.length ? <PlanCard settled icon={<span className="plan-mark">{mark}</span>} title={title} timer={duration}
        status={info.state === "aborted" ? "已中断" : info.state === "failed" ? "失败" : "已完成"}
        statusTone={info.state === "failed" ? "fail" : "done"} steps={steps}/> : null}
      <TaskRows rows={taskRows(plan)}/>
    </div>
  );
}

export function TurnPlanToggle({ plan, open, onToggle }: { plan: CliTurnPlan; open: boolean; onToggle(): void }) {
  const count = plan.steps.length || plan.agents.length + plan.jobs.length;
  const label = plan.steps.length ? `${count} 步` : `${count} 个子任务`;
  return (
    <button type="button" className="na-plan-toggle" aria-expanded={open} title={open ? "收起计划" : "查看计划"} onClick={onToggle}>
      <ListChecks size={13} strokeWidth={1.75} aria-hidden="true"/>
      <span>{label}</span>
    </button>
  );
}
