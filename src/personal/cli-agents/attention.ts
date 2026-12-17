import type { CliAttentionView, CliSessionKey } from "../../../shared/cli-agents";

export type { CliAttentionDispatch, CliAttentionOwner, CliAttentionPhase, CliAttentionView } from "../../../shared/cli-agents";

export function isUnreadResult(phase: CliAttentionView["phase"] | undefined): boolean {
  return phase === "done" || phase === "asked";
}

/** The latest `attention` push, keyed for the list and the pane. */
export interface AttentionSnapshot {
  byKey: ReadonlyMap<CliSessionKey, CliAttentionView>;
  needsYou: number;
  unread: number;
}
