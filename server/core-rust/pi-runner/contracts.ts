// Self-contained worker contract types for the standalone Rust Core pi-runner.
// Source semantics: server/personal-os/contracts.ts and server/personal-os/handover-format.ts.
import type { FileEntry } from "@earendil-works/pi-coding-agent";
import type { MaintenanceOutcome, SummarySegment } from "./protocol.ts";

export interface HandoverJobReport {
  ref: string;
  jobId: string;
  title: string;
  state: string;
  reportedAt: number;
  summary: string;
  detail?: string;
}

// systemPrompt is the stable system message; volatilePrompt is injected per request before the newest model turn.
export interface ModelPermit {
  invokeId: string;
  systemPrompt: string;
  volatilePrompt: string;
}

export interface HandoverContextReply {
  workingNote: string | null;
  jobReports: HandoverJobReport[];
  notesSnapshot: Record<string, number>;
  /** Epoch ms when the working note and job reports were gathered. */
  gatheredAt: number;
  /** One-line-per-entry summary index of the covered conversation entries. */
  entryIndex: string[];
}

export interface PreparedHandoverBrief {
  firstEntry: string;
  lastEntry: string;
  startedAt: number;
  endedAt: number;
  body: string;
  segments?: SummarySegment[];
  ruleRevision?: number;
  createdAt: number;
}

export interface WorkerEvent {
  type: "request" | "tool" | "extension_tool" | "snapshot" | "delta" | "done" | "error" | "compact" | "handover_context" | "handover_discard";
  requestId?: string;
  entries?: FileEntry[];
  inputs?: string[];
  providerId?: string;
  entryId?: string;
  args?: Record<string, unknown>;
  /** Pi tool name for bridged or third-party extension tool calls. */
  toolName?: string;
  /** Raw model-proposed arguments for bridged extension tools before Core mapping. */
  rawArgs?: Record<string, unknown>;
  /** Lifecycle phase and result for third-party Pi extension tool tracing. */
  phase?: "start" | "end";
  result?: unknown;
  isError?: boolean;
  text?: string;
  error?: string;
  inputTokens?: number;
  outputTokens?: number;
  invokeId?: string;
  /** Number of streamed UTF-16 units preceding the final assistant message. */
  progressLength?: number;
  purpose?: "answer" | "compact";
  modelStatus?: "succeeded" | "failed" | "cancelled";
  /** Handover compact RPC mode: prepare (store only), activate (commit newly written), activate_prepared (commit stored), or record_failure. */
  compactMode?: "prepare" | "activate" | "activate_prepared" | "record_failure";
  firstEntry?: string;
  lastEntry?: string;
  startedAt?: number;
  endedAt?: number;
  gatheredAt?: number;
  coveredIds?: string[];
  isEpisodeBoundary?: boolean;
  contextTokens?: number;
  originalTokens?: number;
  notesSnapshot?: Record<string, number>;
  durationMs?: number;
  cacheRead?: number;
  cacheWrite?: number;
  // The worker's own estimate of the request this receipt (inputTokens) belongs to.
  estimatedTokens?: number;
  // Shared cooldown & incremental compaction metadata.
  checkpointId?: string;
  strategy?: string;
  savedTokens?: number;
  batchScalePct?: number;
  segments?: SummarySegment[];
  ruleRevision?: number;
  decisionReason?: string;
  compactTrace?: {
    stage: "stream" | "first_text_timeout" | "idle_timeout" | "total_timeout" | "finish" | "segment" | "merge" | "coverage" | "reduction";
    firstTextMs?: number;
    streamMs?: number;
    elapsedMs: number;
    limitMs: number;
  };
  // Staged latency metadata (monotonic ms, metadata-only).
  firstValidTextMs?: number;
  contextPrepMs?: number;
  emptyHeartbeatCount?: number;
  // Finish metadata for maintenance outcomes and post-turn pressure scheduling.
  maintenanceOutcome?: MaintenanceOutcome;
  contextEstimate?: number;
  contextWindow?: number;
  preparedDeferredReason?: string;
}
