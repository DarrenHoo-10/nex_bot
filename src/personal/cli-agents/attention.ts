import type { CliAttentionView, CliSessionKey } from "../../../shared/cli-agents";

export type { CliAttentionDispatch, CliAttentionPhase, CliAttentionView } from "../../../shared/cli-agents";

export function isUnreadResult(phase: CliAttentionView["phase"] | undefined): boolean {
  return phase === "done" || phase === "asked";
}

export const followUpLabel = (count: number) => `续派 ${count} 次`;

/** The same status in the session row, dispatch header and quick preview. */
export function attentionBadge(
  view: Pick<CliAttentionView, "phase"> & { dispatch?: { reworkCount?: number } },
  asked: number,
) {
  switch (view.phase) {
    case "error": return { tone: "failed", label: "出错" };
    case "needs_you": return { tone: "waiting", label: asked > 1 ? `等你处理 ${asked}` : "等你处理" };
    case "decide": return { tone: "waiting", label: "待你决定" };
    case "asked": return { tone: "done", label: "在问你" };
    case "dispatched": {
      const count = view.dispatch?.reworkCount ?? 0;
      return { tone: "bot", label: count > 0 ? followUpLabel(count) : "派活中" };
    }
    case "completed": return { tone: "done", label: "已完成" };
    case "failed": return { tone: "failed", label: "失败" };
    case "cancelled": return { tone: "muted", label: "已取消" };
    default: return null;
  }
}

/** The latest `attention` push, keyed for the list and the pane. */
export interface AttentionSnapshot {
  byKey: ReadonlyMap<CliSessionKey, CliAttentionView>;
  needsYou: number;
  unread: number;
}
