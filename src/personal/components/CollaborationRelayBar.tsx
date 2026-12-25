// Compact step-by-step relay bar inside a collaboration card.
// Steps wrap naturally (no horizontal scroll), fold older hops into "前 N 步", and omit arrows before parallel steps.
import { Fragment } from "react";
import { ChevronRight } from "lucide-react";
import type { BotCollaborationMember, BotCollaborationStep } from "../../../shared/bot-collaboration";
import { buildRelayView, memberLabel } from "../bot-collaborations";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";

export interface CollaborationRelayBarProps {
  steps: readonly BotCollaborationStep[];
  members: readonly BotCollaborationMember[];
  ended: boolean;
  expanded: boolean;
  onExpandAll(): void;
  onOpenMember(memberName: string, opener: HTMLElement): void;
}

export function CollaborationRelayBar({
  steps,
  members,
  ended,
  expanded,
  onExpandAll,
  onOpenMember,
}: CollaborationRelayBarProps) {
  const view = buildRelayView(steps, members, { ended, expanded });
  if (!view.visible.length) return null;

  return (
    <div className="collab-relay" role="list" aria-label="协作接力">
      {view.hiddenCount > 0 ? (
        <button
          type="button"
          className="collab-hop is-fold"
          aria-label={`展开更早的 ${view.hiddenCount} 步`}
          onClick={onExpandAll}
        >
          <span className="collab-hop-pill">前 {view.hiddenCount} 步</span>
        </button>
      ) : null}
      {view.visible.map(({ step, showArrowBefore, clickable }) => {
        const engineName = memberLabel(step.engine);
        const pill = (
          <span className="collab-hop-pill" data-state={step.state}>
            <HarnessMark agentId={step.engine} size="sm" />
            <span className="collab-hop-label">{step.label}</span>
          </span>
        );
        return (
          <Fragment key={step.id}>
            {showArrowBefore ? (
              <ChevronRight size={13} className="collab-relay-arrow" aria-hidden="true" />
            ) : null}
            <span className="collab-hop-slot" role="listitem">
              {clickable ? (
                <button
                  type="button"
                  className="collab-hop"
                  data-state={step.state}
                  aria-label={`${engineName}：${step.label}，查看成员进展`}
                  onClick={(event) => onOpenMember(step.member, event.currentTarget)}
                >
                  {pill}
                </button>
              ) : (
                <span className="collab-hop is-static" data-state={step.state}>
                  {pill}
                </span>
              )}
            </span>
          </Fragment>
        );
      })}
    </div>
  );
}
