import type { FileEntry } from "@earendil-works/pi-coding-agent";

export interface RuntimeInput { id: string; text: string; hash: string; seq: number }
// systemPrompt is the stable system message; volatilePrompt is injected per request before the newest model turn.
export interface ModelPermit { invokeId: string; systemPrompt: string; volatilePrompt: string }
export interface WorkerConfig {
  // 'answer' (default) runs a task. 'maintain' only reduces the stored projection ahead of the next turn:
  // no input, no answering model, no tools; it saves through `snapshot`, reports `done` and exits. It has no task.
  mode?: "answer" | "maintain";
  taskId?: string; conversationId: string; runtimeId: string; generation: number; dir: string;
  /** Also includes already applied inputs when a task resumes. */
  taskInputIds?: string[];
  cacheReceipt?: { at: number; tokens: number };
  provider: string; endpoint: string; model: string; apiKey: string; systemPrompt: string; volatilePrompt: string;
  contextWindow: number; maxOutputTokens: number;
  // The provider ("供应商") the model belongs to, and the reasoning effort the model offers nearest to the
  // assistant's choice (see reasoning.ts). "off" or absent: no reasoning parameters are sent.
  connectionId?: string; reasoning?: "off" | "low" | "medium" | "high" | "xhigh" | "max"; imageInput?: boolean;
  // Window shared by the summarizer and its chat fallback for digests, turn summaries and episode archives.
  tidyWindow?: number;
  // Configurable idle compaction threshold. Live requests use the model window and output reserve.
  contextBudget?: number;
  // Reduction targets (entry:<id> tool results, range:<first>..<last> history batches) that Core has seen fail and
  // is backing off from or has given up on. A live history fold can try them again.
  blocked?: string[];
  // Set by Core when the input that opens this run's turn also opens a new episode (a 6 h gap or an explicit
  // new topic): before the first model request the worker closes the previous episode (see closeEpisode).
  episode?: { reason: "gap" | "topic"; inputId: string };
  // Real/estimated token ratio of this model; scales the count that starts context reduction, never a capacity check. 1 when unknown.
  calibration?: number;
  entries?: FileEntry[]; inputs: RuntimeInput[];
  history?: Array<{ref:string;role:string;content:string}>;
  /** Explicit Pi extension paths (files or directories) managed by NexBot. */
  extensionPaths?: string[];
  /** When true, outbound model requests in the Pi worker must use HTTPS with DNS-pinned public IP enforcement. */
  restrictPrivateNetwork?: boolean;
  /** Exact public DNS hostnames exempted from private-IP DNS rejection for model requests in this worker. */
  allowedPrivateModelHosts?: string[];
}
export interface WorkerEvent {
  type: "request" | "tool" | "extension_tool" | "snapshot" | "delta" | "done" | "error" | "compact";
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
  firstEntry?: string; lastEntry?: string; contextTokens?: number;
  summaryMaxTokens?: number;
  /** Intermediate batches carry history forward but cannot commit the conversation's working note. */
  partialBatch?: boolean;
  // What a compact request is for: a single tool result digest (plain text), a summary of earlier turns
  // (JSON {workingNote, history}, the default) or the archive of a closed episode (structured JSON).
  summaryKind?: "result" | "history" | "episode";
  /** A text-only summary already obtained via a metered chat-prefix request. */
  prefixHistory?: string;
  // The episode a summaryKind 'episode' request closes: its entry range and times (from the entries' own timestamps).
  episode?: { firstEntry: string; lastEntry: string; startedAt: number; endedAt: number };
  cacheRead?: number; cacheWrite?: number;
  // The worker's own estimate of the request this receipt (inputTokens) belongs to.
  estimatedTokens?: number;
}
export interface WorkerReply { type: "start" | "reply" | "steer" | "stop"; config?: WorkerConfig; requestId?: string; result?: unknown; error?: string; input?: RuntimeInput }
