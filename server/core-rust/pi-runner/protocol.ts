import { once } from "node:events";
import { createHash, randomUUID } from "node:crypto";


export type Media = { attachmentRef: string; mime: string };
type Json = string | number | boolean | null | readonly Json[] | { [key: string]: Json };
export type Call = { callId: string; providerId: string; name: string; arguments: Record<string, Json> };
export type Result = { callId: string; result: unknown; outcome: "succeeded" | "failed" | "cancelled" | "rejected" | "validation_failed" | "interrupted" | "unknown"; media: Media[] };
export type Part = { type: "text"; text: string } | ({ type: "media" } & Media);
export type Input = { eventId: string; seq: number; delivery: "prompt" | "steer" | "supplement"; requestHash: string; content: Part[] };
type Block = Part | ({ type: "tool_request" } & Call);
type Tool = { name: string; description: string; inputSchema: Record<string, unknown>; promptSnippet?: string; promptGuidelines?: string[] };
export type CompactionCooldown = {
  checkpointId: string;
  strategy: string;
  attempts: number;
  maxAttempts: number;
  nextAt: number;
  batchScalePct: number;
  exhausted: boolean;
  lastErrorClass?: string;
};
export type SummarySegment = {
  id: string;
  index: number;
  firstEntry: string;
  lastEntry: string;
  startedAt: number;
  endedAt: number;
  originalTokens: number;
  summaryTokens: number;
  body: string;
  archived?: boolean;
};
export type CacheTelemetry = {
  model: string;
  connectionId?: string;
  knownSamples: number;
  cacheHitSamples: number;
  avgCacheReadRatio?: number;
  lastCacheReadTokens?: number;
  lastInputTokens?: number;
  lastAnswerAt?: number;
  modelOrRouteChanged?: boolean;
};
export type CompactionState = {
  lastCheckpointId?: string;
  preparedFirstEntry?: string;
  preparedLastEntry?: string;
  preparedBody?: string;
  preparedSegments?: SummarySegment[];
  ruleRevision?: number;
  cacheTelemetry?: CacheTelemetry;
  cooldown?: CompactionCooldown;
  explicitTopicBoundaryEntry?: string;
};
export type MaintenanceOutcomeKind =
  | "succeeded"
  | "local_only"
  | "not_needed"
  | "interrupted"
  | "retryable_failure"
  | "failed";
export type MaintenanceOutcome = {
  status: MaintenanceOutcomeKind;
  retryAt?: number;
  errorClass?: string;
  hasMore?: boolean;
  batchInputTokens?: number;
  batchOutputTokens?: number;
  savedTokens?: number;
};
export type Start = {
  mode: "maintain" | "answer"; maintainReason?: "budget" | "prepare"; taskId?: string; taskInputIds: string[];
  inputs: Input[]; tools: Tool[]; policyRef: string; deadline: number; committedThrough: number;
  apiProtocol: "openai_completions" | "anthropic_messages"; authScheme: "x_api_key" | "bearer" | "anthropic_oauth";
  provider: string; model: string; endpoint: string; conversationId: string;
  contextWindow: number; maxOutputTokens: number; systemPrompt: string; volatilePrompt: string;
  reasoning?: "off" | "low" | "medium" | "high" | "xhigh" | "max"; imageInput?: boolean;
  contextBudget?: number; calibration?: number; calibrationTrusted?: boolean;
  blockedRanges: { firstEntry: string; lastEntry: string }[];
  openingGap?: { inputId: string; gapMs: number; topic: boolean };
  preparedHandover?: {
    branchHead: string;
    historyThrough: number;
    privacyEpoch: number;
    firstEntry: string;
    lastEntry: string;
    startedAt: number;
    endedAt: number;
    body: string;
    segments?: SummarySegment[];
    ruleRevision?: number;
    createdAt: number;
  };
  compactionState?: CompactionState;
  handoverIdleTimeoutMs?: number; handoverTotalTimeoutMs?: number; handoverExtendedTimeoutMs?: number;
  restrictPrivateNetwork?: boolean; allowedPrivateModelHosts?: string[];
};
export type RecordBody =
  | { kind: "session_start"; payload: { model: string } }
  | { kind: "input"; payload: { input_seq: number; request_hash: string; delivery: Input["delivery"]; content: Part[] } }
  | { kind: "assistant"; payload: { content: Block[] } }
  | { kind: "tool_request"; payload: Call }
  | { kind: "tool_result"; payload: Result }
  | { kind: "notice"; payload: { role: "system" | "user" | "assistant"; content: Part[] } }
  | { kind: "excerpt"; payload: { history_through?: number; target_id: string; content: Part[] } }
  | { kind: "branch"; payload: { from_event_id: string; branch_id: string } }
  | { kind: "summary"; payload: { history_through?: number; from: number; through: number; content: Part[] } }
  | { kind: "handover"; payload: { history_through?: number; source_first_id: string; source_first_ms: number;
      source_last_id: string; source_last_ms: number; from: number; through: number; keep_from: string; summary: string; segments?: SummarySegment[]; checkpoint: string; episode?: string } }
  | { kind: "redaction"; payload: { reason: "forgotten" | "deleted" | "replaced"; event_ids: string[]; privacy_epoch: number } };
export type Entry = RecordBody & {
  event_id: string; seq: number; parent_id: string | null; conversation_id: string;
  source_ref: string | null; schema_version: 1; created_ms: number;
};
export type Snapshot = {
  schema_version: 1; anchor?: { parent_id: string; parent_seq: number; first_id: string; summary_id: string; summary_seq: number; through: number; privacy_epoch: number; branch_id: string } | null;
  events: Entry[]; applied_input_ids: string[]; consumed_input_ids: string[]; progress_length: number;
  checkpoint: { schema_version: 1; conversation_id: string; through: number; branch_id: string; branch_head: string; privacy_epoch: number;
    summary_id: string | null; model: string; pending_call_ids: string[]; pending_input_ids: string[] };
};
type Chunk = { page: number; lastPage: boolean; checkpointId: string; through: number; baseId: string | null; part: number; parts: number; totalBytes: number; digest: string; data: string };
export type Frame = { v: number; run: string; generation: number; seq: number; requestId?: string; type: string; payload: Record<string, unknown> };
const MAX = 1024 * 1024;

const TOTAL = 32 * MAX;
const hash = (bytes: Buffer) => createHash("sha256").update(bytes).digest("hex");
const invalid = () => new Error("Invalid frame");

export class Pipe {
  run = "";
  generation = 0;
  base = "";
  private received = 0;
  private sent = 0;
  private waiting = new Map<string, { type: string; seq: number; resolve: (value: unknown) => void; reject: (error: Error) => void }>();
  private chunks: Buffer[] = [];
  private page = 0;
  private history = "";
  private final = false;
  private decoder = new TextDecoder("utf-8", { fatal: true });
  private limit = MAX;
  private sending = false;
  private pending: (() => void)[] = [];
  private tools: string[] = [];
  private context = 0;
  get part() { return Math.min(MAX / 2, Math.floor(this.limit / 2)); }
  private header?: Chunk;
  private closed = false;
  onStart?: (start: Start, history: Snapshot) => void;
  onInput?: (input: Input) => void;
  onCancel?: () => void;

  private write(type: string, payload: unknown, requestId?: string) {
    if (this.closed) throw invalid();
    const data = Buffer.from(JSON.stringify({ v: 1, run: this.run, generation: this.generation, seq: this.sent + 1, requestId, type, payload }));
    if (data.length > this.limit || process.stdout.writableLength > TOTAL) throw invalid();
    const prefix = Buffer.alloc(4);
    prefix.writeUInt32BE(data.length);
    process.stdout.write(Buffer.concat([prefix, data]));
    return ++this.sent;
  }

  send(type: string, payload: unknown) {
    if (this.sending && type !== "Pong") this.pending.push(() => this.write(type, payload));
    else this.write(type, payload);
  }

  request<T>(type: string, payload: unknown, response: string): Promise<T> {
    const key = randomUUID();
    return new Promise<T>((resolve, reject) => {
      const write = () => {
        if (this.closed) return reject(invalid());
        const seq = this.write(type, payload, key);
        this.waiting.set(key, { seq, type: response, resolve: value => resolve(value as T), reject });
      };
      if (this.sending) this.pending.push(write);
      else write();
    });
  }

  async save(snapshot: Snapshot) {
    if (this.sending) throw invalid();
    const data = Buffer.from(JSON.stringify(snapshot));
    if (data.length > TOTAL) throw invalid();
    const header = { checkpointId: randomUUID(), baseId: this.base, through: snapshot.checkpoint.through,
      page: 0, lastPage: true, parts: Math.ceil(data.length / this.part), totalBytes: data.length, digest: hash(data) };
    const key = randomUUID();
    // Keep the gate closed through the commit, including while drain yields.
    // Pong has no business side effects and must bypass this queue.
    this.sending = true;
    try {
      for (let part = 0; part < header.parts; part++) {
        this.write("Checkpoint", { ...header, part, data: data.subarray(part * this.part, (part + 1) * this.part).toString("base64") }, key);
        if (part + 1 < header.parts && process.stdout.writableNeedDrain) await once(process.stdout, "drain");
      }
      const ack = await new Promise<unknown>((resolve, reject) => {
        this.waiting.set(key, { seq: this.sent, type: "Ack", resolve, reject });
      });
      if ((ack as { committedThrough: number }).committedThrough !== header.through) throw invalid();
      this.base = header.checkpointId;
    } catch (error) {
      this.close();
      throw error;
    } finally {
      this.sending = false;
      for (const write of this.pending.splice(0)) write();
    }
  }

  fail(code: string) {
    if (this.closed) return;
    if (this.run && !this.sending) this.write("Failure", { code });
    this.close();
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    this.onCancel?.();
    for (const op of this.waiting.values()) op.reject(new Error("Cancelled"));
    this.waiting.clear();
  }

  private accept(frame: Frame, engine: string) {
    if (frame.v !== 1 || !frame.run || frame.seq !== ++this.received || !Number.isSafeInteger(frame.generation)) throw invalid();
    const { type, payload, requestId } = frame;
    if (frame.seq === 1) {
      this.run = frame.run;
      this.generation = frame.generation;
      const contentTypes = ["text","media","tool_request","tool_result"];
      const tools = payload.tools as string[];
      if (type !== "Hello" || payload.major !== 1 || !(payload.sessionVersions as number[])?.includes(1) ||
          !Number.isSafeInteger(payload.minor) || Number(payload.minor) < 0) return this.fail("unsupported_version");
      if (!Array.isArray(payload.contentTypes) || !payload.contentTypes.every(t => contentTypes.includes(t)) ||
          !Array.isArray(tools) || tools.length > 256 || new Set(tools).size !== tools.length ||
          tools.some(name => typeof name !== "string" || !/^[a-zA-Z0-9_.-]{1,128}$/.test(name)) ||
          (payload.required as string[])?.length || !payload.compression || !payload.streaming ||
          !Number.isSafeInteger(payload.contextTokens) || Number(payload.contextTokens) < 1 || Number(payload.contextTokens) > 16_777_216 ||
          !Number.isSafeInteger(payload.maxFrameBytes) || Number(payload.maxFrameBytes) < 65536) return this.fail("unsupported_capability");
      this.limit = Math.min(MAX, Number(payload.maxFrameBytes));
      this.context = Number(payload.contextTokens);
      this.tools = tools;
      this.send("Ready", { major: 1, minor: 0, sessionVersions: [1], engine, extensions: [], required: [],
        maxFrameBytes: this.limit, tools, contextTokens: this.context, contentTypes, compression: true, streaming: true });
      return;
    }
    if (frame.run !== this.run || frame.generation !== this.generation) throw invalid();
    if (type === "Ping") { this.send("Pong", { nonce: payload.nonce }); return; }
    if (type === "Cancel") { this.close(); return; }
    if (!this.base) {
      if (type === "Checkpoint") {
        const part = payload as Chunk;
        if (!this.chunks.length) {
          if (this.header && part.through !== this.header.through) throw invalid();
          this.header = part;
        }
        const head = this.header;
        if (!head || this.final || part.page !== this.page || part.part !== this.chunks.length || part.checkpointId !== this.run ||
          part.baseId != null || part.totalBytes <= 0 || part.totalBytes > TOTAL || part.parts !== Math.ceil(part.totalBytes / this.part) ||
          part.part >= part.parts || part.digest !== head.digest || part.lastPage !== head.lastPage || part.totalBytes !== head.totalBytes ||
          part.through !== head.through) throw invalid();
        const bytes = Buffer.from(part.data, "base64");
        if (bytes.length !== Math.min(this.part, part.totalBytes - this.part * part.part)) throw invalid();
        this.chunks.push(bytes);
        if (this.chunks.length === part.parts) {
          const page = Buffer.concat(this.chunks);
          if (hash(page) !== part.digest) throw invalid();
          this.history += this.decoder.decode(page, { stream: !part.lastPage });
          this.page++;
          this.final = part.lastPage;
          this.chunks = [];
        }
        return;
      }
      if (type !== "StartRun" || !this.header || !this.final) throw invalid();
      const snapshot = JSON.parse(this.history) as Snapshot;
      this.history = "";
      const config = payload as Start;
      if (snapshot.schema_version !== 1 || snapshot.checkpoint.schema_version !== 1 ||
          snapshot.checkpoint.through !== this.header.through || config.committedThrough !== this.header.through ||
          config.conversationId !== snapshot.checkpoint.conversation_id || config.deadline <= Date.now() ||
          config.contextWindow > this.context || JSON.stringify(config.tools.map(t => t.name)) !== JSON.stringify(this.tools)) throw invalid();
      if (!(config.apiProtocol === "openai_completions" ? config.authScheme === "bearer" :
        config.apiProtocol === "anthropic_messages" && ["x_api_key","anthropic_oauth"].includes(config.authScheme))) {
        return this.fail("invalid_config");
      }
      this.base = this.run;
      this.header = undefined;
      this.onStart?.(config, snapshot);
      return;
    }
    if (type === "AddInput") { this.onInput?.(payload as Input); return; }
    const pending = requestId && this.waiting.get(requestId);
    if (!pending) throw invalid();
    if (type === "ToolPending" && pending.type === "ToolResult") return;
    this.waiting.delete(requestId);
    if (type === "Failure") pending.reject(new Refusal(String(payload.code)));
    else if (type !== pending.type || (type === "Ack" && payload.seq !== pending.seq)) throw invalid();
    else pending.resolve(payload);
  }

  async listen(engine: string) {
    const prefix = Buffer.alloc(4);
    let target = prefix, offset = 0;
    const decoder = new TextDecoder("utf-8", { fatal: true });
    for await (const chunk of process.stdin) {
      for (let at = 0; at < chunk.length;) {
        const n = Math.min(chunk.length - at, target.length - offset);
        chunk.copy(target, offset, at, at + n);
        offset += n;
        at += n;
        if (offset < target.length) continue;
        offset = 0;
        if (target === prefix) {
          const size = prefix.readUInt32BE();
          if (!size || size > this.limit) throw invalid();
          target = Buffer.allocUnsafe(size);
        } else {
          this.accept(JSON.parse(decoder.decode(target)), engine);
          if (this.closed) return;
          target = prefix;
        }
      }
    }
    this.close();
  }
}

export class Refusal extends Error {}
