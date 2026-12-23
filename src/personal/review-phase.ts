// How a review gate reads to a person. The writer and the reviewer of a pair carry the same phase, so what it means
// depends on which of the two is asked.
import type { CliTeamReviewView } from "../../shared/cli-team";

export interface ReviewMember extends CliTeamReviewView { role?: string }
export interface ReviewState { label: string; tone: "run" | "done" | "idle" }

/** Core gives the reviewer it starts for a gate exactly this role. */
export const isGateReviewer = (member: ReviewMember) => !!member.phase && member.role === "审查";

/** Undefined when the plain working state already says it. */
export function reviewState(member: ReviewMember): ReviewState | undefined {
  const round = member.reviewRound ?? 0, issues = member.reviewIssues?.length ?? 0;
  if (isGateReviewer(member)) switch (member.phase) {
    case "waiting":
    case "implementing": return { label: "待审查", tone: "idle" };
    case "reviewing": return { label: `审查中 ${round}/${member.reviewRounds ?? round}`, tone: "run" };
    case "fixing": return { label: issues ? `${issues} 个问题` : "等修改", tone: "idle" };
    case "needs_decision": return issues ? { label: `${issues} 个问题`, tone: "idle" } : { label: "没审成", tone: "idle" };
    case "accepted": return { label: "已通过", tone: "done" };
    default: return;
  }
  switch (member.phase) {
    case "reviewing": return { label: "等审查结果", tone: "idle" };
    case "fixing": return { label: `第 ${round} 次修改`, tone: "run" };
    case "needs_decision": return { label: "等把关裁决", tone: "idle" };
    case "accepted": return { label: round ? "审查通过" : "已完成", tone: "done" };
    default: return;
  }
}

/** Shown while someone has to act on them; a recheck decides again which ones remain. */
export const openIssues = (member: ReviewMember) =>
  isGateReviewer(member) && (member.phase === "fixing" || member.phase === "needs_decision") ? member.reviewIssues ?? [] : [];
export const severeIssue = (severity: string) => /^(p[01]|critical|high)$/i.test(severity);
