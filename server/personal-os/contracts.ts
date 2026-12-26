import type { FileEntry } from "@earendil-works/pi-coding-agent";
import type { HandoverJobReport } from "./handover-format.ts";

export interface RuntimeInput { id: string; text: string; hash: string; seq: number }
// systemPrompt is the stable system message; volatilePrompt is injected per request before the newest model turn.
export interface ModelPermit { invokeId: string; systemPrompt: string; volatilePrompt: string }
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
  createdAt: number;
}
export interface WorkerConfig {
  // 'answer' (default) runs a task. 'maintain' runs background handover preparation or above-S compaction:
  // no input, no answering loop, no tools; calls the conversation's own chat model only via Core-gated streamSimple.
  mode?: "answer" | "maintain";
  maintainReason?: "budget" | "prepare";
  taskId?: string; conversationId: string; runtimeId: string; generation: number; dir: string;
  /** Also includes already applied inputs when a task resumes. */
  taskInputIds?: string[];
  provider: string; endpoint: string; model: string; apiKey: string; systemPrompt: string; volatilePrompt: string;
  contextWindow: number; maxOutputTokens: number;
  // The provider ("供应商") the model belongs to, and the reasoning effort the model offers nearest to the
  // assistant's choice (see reasoning.ts). "off" or absent: no reasoning parameters are sent.
  connectionId?: string; reasoning?: "off" | "low" | "medium" | "high" | "xhigh" | "max"; imageInput?: boolean;
  // Configurable idle compaction threshold. Live requests use the model window and output reserve.
  contextBudget?: number;
  // Reduction targets (range:<first>..<last>) that Core has seen fail and is backing off from or has given up on.
  blocked?: string[];
  /** Gap and explicit new-topic state for the fresh input opening this turn (absent on resume or first input). */
  openingGap?: { inputId: string; gapMs: number; topic: boolean };
  /** Prepared handover stored for this conversation, if any. */
  preparedHandover?: PreparedHandoverBrief;
  /** Stream idle timeout (default 90s), soft total timeout (3m foreground / 10m background), and extended foreground cap (5m when streaming body text). */
  handoverIdleTimeoutMs?: number;
  handoverTotalTimeoutMs?: number;
  handoverExtendedTimeoutMs?: number;
  // Real/estimated token ratio of this model (1 when unknown) and whether enough receipts exist to trust it for capacity checks.
  calibration?: number;
  calibrationTrusted?: boolean;
  entries?: FileEntry[]; inputs: RuntimeInput[];
  history?: Array<{ ref: string; role: string; content: string }>;
  /** Explicit Pi extension paths (files or directories) managed by NexBot. */
  extensionPaths?: string[];
  /** Only the broker: neither the built-in computer tool nor its instructions. For a turn that may only talk. */
  brokerOnly?: boolean;
  /** When true, outbound model requests in the Pi worker must use HTTPS with DNS-pinned public IP enforcement. */
  restrictPrivateNetwork?: boolean;
  /** Exact public DNS hostnames exempted from private-IP DNS rejection for model requests in this worker. */
  allowedPrivateModelHosts?: string[];
}
export interface WorkerEvent {
  type: "request" | "tool" | "extension_tool" | "snapshot" | "delta" | "done" | "error" | "compact" | "handover_context" | "handover_discard";
  requestId?: string; entries?: FileEntry[]; inputs?: string[];
  providerId?: string; entryId?: string; args?: Record<string, unknown>;
  /** Pi tool name for bridged or third-party extension tool calls. */
  toolName?: string;
  /** Raw model-proposed arguments for bridged extension tools before Core mapping. */
  rawArgs?: Record<string, unknown>;
  /** Lifecycle phase and result for third-party Pi extension tool tracing. */
  phase?: "start" | "end";
  result?: unknown;
  isError?: boolean;
  text?: string; error?: string; inputTokens?: number; outputTokens?: number; invokeId?: string;
  /** Number of streamed UTF-16 units preceding the final assistant message. */
  progressLength?: number;
  purpose?: "answer" | "compact";
  modelStatus?: "succeeded" | "failed" | "cancelled";
  /** Handover compact RPC mode: prepare (store only), activate (commit newly written), activate_prepared (commit stored), or record_failure. */
  compactMode?: "prepare" | "activate" | "activate_prepared" | "record_failure";
  firstEntry?: string; lastEntry?: string;
  startedAt?: number; endedAt?: number;
  gatheredAt?: number;
  coveredIds?: string[];
  isEpisodeBoundary?: boolean;
  contextTokens?: number;
  originalTokens?: number;
  notesSnapshot?: Record<string, number>;
  durationMs?: number;
  cacheRead?: number; cacheWrite?: number;
  // The worker's own estimate of the request this receipt (inputTokens) belongs to.
  estimatedTokens?: number;
}
export interface WorkerReply { type: "start" | "reply" | "steer" | "stop"; config?: WorkerConfig; requestId?: string; result?: unknown; error?: string; input?: RuntimeInput }
