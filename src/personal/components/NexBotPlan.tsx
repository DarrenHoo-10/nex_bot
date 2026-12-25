import { approvalButton, canHandleApprovalKey, useApprovalKeyGuard } from "../ui/overlay";
// NexBot's plan card (docs/plans/2026-12-16-tone-ui-redesign.md §4.2): the assistant proposes every
// step first; once approved, the same card follows the work, then folds into one result line.
// Plans arrive in state.plans, folded by Core from the plan.propose and plan.update calls.
import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, ListChecks, ShieldCheck, X } from "lucide-react";
import { api, type NexBotPlanView } from "../api";
import { useElapsed, formatElapsed } from "../ui/motion";
import { PlanCard, StepCounter, type PlanStepState, type PlanStepView } from "../ui/plan";

const MARK: Record<NexBotPlanView["steps"][number]["state"], PlanStepState> = { todo: "todo", running: "run", done: "done", failed: "fail", stopped: "stopped" };

function stepViews(plan: NexBotPlanView): PlanStepView[] {
  return plan.steps.map((step, index) => ({
    key: `${index}:${step.title}`,
    title: step.title,
    state: MARK[step.state],
    detail: step.detail,
    meta: step.note,
  }));
}

// Keys belong to whatever has focus: a field being typed in, or a control Enter would press.
const editable = (target: EventTarget | null) => target instanceof HTMLElement &&
  (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName) || !!target.closest("button, a, [role='button'], [role='menuitem'], summary"));

function WaitingPlan({ plan, onError }: { plan: NexBotPlanView; onError(message: string): void }) {
  const [deciding, setDeciding] = useState<"allow" | "reject">();
  const decide = (allow: boolean) => {
    if (deciding || !plan.approvalId || !plan.argumentHash) return;
    setDeciding(allow ? "allow" : "reject");
    void api("approvals", { id: plan.approvalId, hash: plan.argumentHash, allow })
      .catch((error: unknown) => { setDeciding(undefined); onError(error instanceof Error ? error.message : "操作失败"); });
  };
  const approve = useRef<HTMLButtonElement>(null);
  const reject = useRef<HTMLButtonElement>(null);
  const allowKey = useApprovalKeyGuard();
  // Esc and Enter answer the card, unless you are typing somewhere or the card is out of sight.
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if (event.key !== "Enter" && event.key !== "Escape") return;
      if (event.isComposing || event.defaultPrevented || editable(event.target) || !allowKey(event) || !canHandleApprovalKey(approve.current, event)) return;
      if (event.key === "Enter") { event.preventDefault(); decide(true); }
      else if (event.key === "Escape") { event.preventDefault(); reject.current?.focus({ preventScroll: true }); decide(false); }
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  });
  return (
    <PlanCard className="nexbot-plan" icon={<ListChecks size={17} aria-hidden="true"/>} title={plan.title} status="等你批准" statusTone="attn" steps={stepViews(plan)}
      footer={<>
        <span className="plan-note"><ShieldCheck size={14} aria-hidden="true"/>{plan.note ?? "批准后才会开始执行"}</span>
        <button ref={reject} type="button" className="plan-secondary" {...approvalButton(!!deciding)} onClick={() => decide(false)}>{deciding === "reject" ? "正在拒绝…" : "拒绝"}<kbd>Esc</kbd></button>
        <button ref={approve} data-approval-key="" type="button" className="primary" {...approvalButton(!!deciding)} onClick={() => decide(true)}>{deciding === "allow" ? "正在批准…" : "批准"}<kbd>↩</kbd></button>
      </>}/>
  );
}

function RunningPlan({ plan, onError }: { plan: NexBotPlanView; onError(message: string): void }) {
  const timer = useElapsed(plan.startedAt, true);
  const [stopping, setStopping] = useState(false);
  const done = plan.steps.filter(step => step.state === "done").length;
  const running = plan.steps.findIndex(step => step.state === "running");
  const stop = () => {
    setStopping(true);
    void api("cancel", { taskId: plan.taskId }).catch((error: unknown) => { setStopping(false); onError(error instanceof Error ? error.message : "停止失败"); });
  };
  return (
    <PlanCard className="nexbot-plan" icon={<ListChecks size={17} aria-hidden="true"/>} title={plan.title} timer={timer} status="运行中" steps={stepViews(plan)}
      footer={<>
        <StepCounter current={running >= 0 ? running + 1 : Math.min(done + 1, plan.steps.length)} total={plan.steps.length}/>
        <button type="button" className="plan-stop" disabled={stopping} onClick={stop}><span className="sq" aria-hidden="true"/>{stopping ? "正在停止…" : "停止"}</button>
      </>}/>
  );
}

const ENDED_LABEL = { done: "已完成", stopped: "已停止", rejected: "已拒绝", failed: "失败" } as const;

/** A finished plan is one line: the result, and its steps on request. */
function EndedPlan({ plan }: { plan: NexBotPlanView & { status: keyof typeof ENDED_LABEL } }) {
  const [open, setOpen] = useState(false);
  const done = plan.steps.filter(step => step.state === "done").length;
  const line = plan.status === "done" ? plan.summary || plan.title
    : plan.status === "rejected" ? `你没有批准「${plan.title}」`
    : plan.status === "stopped" ? `已停止 · 完成 ${done} / ${plan.steps.length} 步${done ? "，已做的改动不会自动撤回" : ""}`
    : `第 ${done + 1} 步出错 · 完成 ${done} / ${plan.steps.length} 步`;
  const duration = plan.endedAt && plan.status !== "rejected" ? formatElapsed(plan.endedAt - plan.startedAt) : undefined;
  return (
    <div className="nexbot-plan-ended" data-status={plan.status}>
      <button type="button" className="plan-summary" aria-expanded={open} onClick={() => setOpen(value => !value)}>
        <span className="plan-summary-mark" aria-hidden="true">{plan.status === "done" ? <Check size={13} strokeWidth={2.4}/> : plan.status === "rejected" ? <X size={13} strokeWidth={2.4}/> : <i/>}</span>
        <span className="plan-summary-text">{line}</span>
        <span className="plan-summary-more">{plan.steps.length} 步<ChevronDown size={14} aria-hidden="true"/></span>
      </button>
      {open ? <PlanCard settled className="nexbot-plan" icon={<ListChecks size={17} aria-hidden="true"/>} title={plan.title} timer={duration}
        status={ENDED_LABEL[plan.status]} statusTone={plan.status === "failed" ? "fail" : "done"} steps={stepViews(plan)}/> : null}
    </div>
  );
}

export function NexBotPlan({ plan, onError }: { plan: NexBotPlanView; onError(message: string): void }) {
  return (
    <article className="message assistant plan-message" data-plan-status={plan.status}>
      <span className="message-gutter" aria-hidden="true"/>
      <div className="message-body">
        {plan.status === "waiting" ? <WaitingPlan plan={plan} onError={onError}/>
          : plan.status === "running" ? <RunningPlan plan={plan} onError={onError}/>
          : <EndedPlan plan={plan as NexBotPlanView & { status: keyof typeof ENDED_LABEL }}/>}
      </div>
    </article>
  );
}
