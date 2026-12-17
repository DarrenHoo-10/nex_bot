// Task plan card and task rows (docs/plans/2026-12-16-tone-ui-redesign.md §4), shared by NexBot and
// NexAgent. Step marks: done fills and draws its check, running is the comet ring around the step
// number, todo is a dashed outline, waiting for approval is an accent ring. Styles: ../plan.css.
import type { ReactNode } from "react";
import { cn } from "./cn";
import { RollText } from "./motion";

export type PlanStepState = "done" | "run" | "todo" | "wait" | "fail" | "stopped";
export const PLAN_STATE_LABEL: Record<PlanStepState, string> = {
  done: "已完成", run: "进行中", todo: "待办", wait: "等你批准", fail: "失败", stopped: "已停止",
};

export interface PlanStepView {
  key?: string;
  title: ReactNode;
  state: PlanStepState;
  /** A second line, such as what the running step is doing now. */
  detail?: ReactNode;
  /** Right-aligned note, such as a count. */
  meta?: ReactNode;
}

export function StepMark({ state, index }: { state: PlanStepState; index: number }) {
  return (
    <i className="st" aria-hidden="true">
      <svg viewBox="0 0 16 16">{state === "fail" ? <path d="M5 5l6 6M11 5l-6 6"/> : <path d="M3.5 8.5l3 3 6-7"/>}</svg>
      <b>{state === "stopped" ? "" : index + 1}</b>
    </i>
  );
}

export function PlanSteps({ steps, settled = false }: { steps: readonly PlanStepView[]; settled?: boolean }) {
  return (
    <ol className={cn("plan-steps", settled && "no-draw")}>
      {steps.map((step, index) => (
        <li key={step.key ?? index} data-s={step.state}>
          <StepMark state={step.state} index={index}/>
          <span className="plan-step-copy">
            <span className="plan-step-title">{step.title}</span>
            {step.detail ? <small>{step.detail}</small> : null}
          </span>
          {step.meta ? <em>{step.meta}</em> : null}
          <span className="sr-only">，{PLAN_STATE_LABEL[step.state]}</span>
        </li>
      ))}
    </ol>
  );
}

export function PlanCard({ icon, title, timer, status, statusTone, steps, footer, settled, className, label = "任务计划" }: {
  icon?: ReactNode;
  title: string;
  timer?: string;
  status?: ReactNode;
  statusTone?: "attn" | "done" | "fail";
  steps: readonly PlanStepView[];
  footer?: ReactNode;
  /** Already-finished plans render without the draw-in animation. */
  settled?: boolean;
  className?: string;
  label?: string;
}) {
  return (
    <section className={cn("plan-card", className)} aria-label={label}>
      <header className="plan-head">
        {icon}
        <strong title={title}>{title}</strong>
        <span className="plan-meta">
          {timer ? <time className="plan-timer">{timer}</time> : null}
          {status ? <span className="plan-state" data-tone={statusTone}>{status}</span> : null}
        </span>
      </header>
      <PlanSteps steps={steps} settled={settled}/>
      {footer ? <footer className="plan-foot">{footer}</footer> : null}
    </section>
  );
}

/** 第 N / M 步, the step number rolling as it advances. */
export function StepCounter({ current, total }: { current: number; total: number }) {
  return <span className="plan-count">第 <RollText text={String(current)}/> / {total} 步</span>;
}

export interface TaskRowView {
  key: string;
  title: string;
  /** 子代理, 后台任务 */
  kind: string;
  state: "done" | "run" | "fail";
}

const TASK_STATE_LABEL = { done: "已完成", run: "运行中", fail: "失败" } as const;

/** Live sub-agents and background jobs as capsules under the plan. */
export function TaskRows({ rows }: { rows: readonly TaskRowView[] }) {
  if (!rows.length) return null;
  return (
    <ul className="task-rows" aria-label="子任务">
      {rows.map(row => (
        <li key={row.key} className="task-row" data-s={row.state}>
          <StepMark state={row.state} index={0}/>
          <strong title={row.title}>{row.title}</strong>
          <small>{row.kind}</small>
          <span className="task-row-state">{TASK_STATE_LABEL[row.state]}</span>
        </li>
      ))}
    </ul>
  );
}
