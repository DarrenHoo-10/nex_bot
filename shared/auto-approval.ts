export type ApprovalModel = { connectionId: string; model: string };
export interface ApprovalSettings {
  enabled: boolean;
  selection: ApprovalModel | null;
  script: string;
  version: number;
}
export interface ApprovalConfig extends ApprovalSettings {
  defaultScript: string;
  available: boolean;
}
export interface ApprovalReview {
  id: number;
  createdAt: number;
  source: string;
  tool: string;
  summary: string;
  model: string;
  version: number;
  decision: "allow" | "deny" | "ask";
  reason: string;
  elapsedMs: number;
}
export const APPROVAL_SCRIPT_LIMIT = 16_000;
