// Compact step-by-step relay bar inside a collaboration card.
// Steps wrap naturally (no horizontal scroll), fold older hops into "前 N 步", and omit arrows before parallel steps.
import { Fragment } from "react";
import { ChevronRight } from "lucide-react";
import type { BotCollaborationMember, BotCollaborationStep } from "../../../shared/bot-collaboration";
import { formatTeamStopReason } from "../cli-agents/team";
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
      {view.visible.map(({ step, showArrowBefore, clickable, member }) => {
        const engineName = memberLabel(step.engine);
        const stopReason = member?.stop && (step.state === "failed" || step.state === "stopped")
          ? formatTeamStopReason(member.stop)
          : null;
        const handed = Boolean(member?.handedTo);
        const isHandoffStep = step.label.includes("→") || step.label.includes("接手");
        const pill = (
          <span
            className="collab-hop-pill"
            data-state={step.state}
            data-handed={handed ? "1" : undefined}
            data-handoff={isHandoffStep ? "1" : undefined}
            data-stopped-reason={stopReason ? "1" : undefined}
            title={stopReason ?? (handed ? `已交给 ${member!.handedTo}` : undefined)}
          >
            <HarnessMark agentId={step.engine} size="sm" />
            <span className="collab-hop-label">{step.label}</span>
          </span>
        );
        const ariaText = stopReason
          ? `${engineName}：${step.label}（${stopReason}），查看成员进展`
          : handed
            ? `${engineName}：${step.label}（已交给 ${member!.handedTo}），查看成员进展`
            : `${engineName}：${step.label}，查看成员进展`;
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
                  aria-label={ariaText}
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
