import { once } from "node:events";
import { createHash, randomUUID } from "node:crypto";
import type { WorkerConfig } from "../../personal-os/contracts.ts";

export type Media = { attachmentRef: string; mime: string };
type Json = string | number | boolean | null | readonly Json[] | { [key: string]: Json };
export type Call = { callId: string; providerId: string; name: string; arguments: Record<string, Json> };
export type Result = { callId: string; result: unknown; outcome: "succeeded" | "failed" | "cancelled" | "rejected" | "unknown"; media: Media[] };
export type Part = { type: "text"; text: string } | ({ type: "media" } & Media);
export type Input = { eventId: string; seq: number; delivery: "prompt" | "steer" | "supplement"; requestHash: string; content: Part[] };
type Block = Part | ({ type: "tool_request" } & Call);
type Tool = { name: string; description: string; inputSchema: Record<string, unknown> };
export type Start = Omit<WorkerConfig,"dir" | "apiKey" | "runtimeId" | "generation" | "entries" | "history" | "inputs" | "extensionPaths"> &
  { inputs: Input[]; tools: Tool[]; policyRef: string; deadline: number; committedThrough: number };
export type RecordBody =
  | { kind: "session_start"; payload: { model: string } }
  | { kind: "input"; payload: { input_seq: number; request_hash: string; delivery: Input["delivery"]; content: Part[] } }
  | { kind: "assistant"; payload: { content: Block[] } }
  | { kind: "tool_request"; payload: Call }
  | { kind: "tool_result"; payload: Result }
  | { kind: "branch"; payload: { from_event_id: string; branch_id: string } }
  | { kind: "summary"; payload: { from: number; through: number; content: Part[] } }
  | { kind: "handover"; payload: { from: number; through: number; keep_from: string; summary: string; checkpoint: string; episode?: string } }
  | { kind: "redaction"; payload: { reason: "forgotten" | "deleted" | "replaced"; event_ids: string[]; privacy_epoch: number } };
export type Entry = RecordBody & {
  event_id: string; seq: number; parent_id: string | null; conversation_id: string;
  source_ref: string | null; schema_version: 1; created_ms: number;
};
export type Snapshot = {
  events: Entry[]; applied_input_ids: string[]; consumed_input_ids: string[]; progress_length: number;
  checkpoint: { conversation_id: string; through: number; branch_id: string; branch_head: string; privacy_epoch: number;
    summary_id: string | null; model: string; pending_call_ids: string[]; pending_input_ids: string[] };
};
type Chunk = { checkpointId: string; through: number; baseId: string | null; part: number; parts: number; totalBytes: number; digest: string; data: string };
export type Frame = { v: number; run: string; generation: number; seq: number; requestId?: string; type: string; payload: Record<string, unknown> };
const MAX = 1024 * 1024;
const PART = MAX / 2;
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
  private header?: Chunk;
  private closed = false;
  onStart?: (start: Start, history: Snapshot) => void;
  onInput?: (input: Input) => void;
  onCancel?: () => void;

  send(type: string, payload: unknown, requestId?: string) {
    if (this.closed) throw invalid();
    const data = Buffer.from(JSON.stringify({ v: 1, run: this.run, generation: this.generation, seq: this.sent + 1, requestId, type, payload }));
    if (data.length > MAX || process.stdout.writableLength > TOTAL) throw invalid();
    const prefix = Buffer.alloc(4);
    prefix.writeUInt32BE(data.length);
    process.stdout.write(Buffer.concat([prefix, data]));
    return ++this.sent;
  }

  request<T>(type: string, payload: unknown, response: string): Promise<T> {
    const key = randomUUID();
    const seq = this.send(type, payload, key);
    return new Promise<T>((resolve, reject) => {
      this.waiting.set(key, { seq, type: response, resolve: value => resolve(value as T), reject });
    });
  }

  async save(snapshot: Snapshot) {
    const data = Buffer.from(JSON.stringify(snapshot));
    if (data.length > TOTAL) throw invalid();
    const header = { checkpointId: randomUUID(), baseId: this.base, through: snapshot.checkpoint.through,
      parts: Math.ceil(data.length / PART), totalBytes: data.length, digest: hash(data) };
    const key = randomUUID();
    for (let part = 0; part < header.parts; part++) {
      this.send("Checkpoint", { ...header, part, data: data.subarray(part * PART, (part + 1) * PART).toString("base64") }, key);
      // Install the waiter synchronously with the final write so a fast ACK cannot race it.
      if (part + 1 < header.parts && process.stdout.writableNeedDrain) await once(process.stdout, "drain");
    }
    const ack = await new Promise<unknown>((resolve, reject) => {
      this.waiting.set(key, { seq: this.sent, type: "Ack", resolve, reject });
    });
    if ((ack as { committedThrough: number }).committedThrough !== header.through) throw invalid();
    this.base = header.checkpointId;
  }

  fail(code: "unknown_effect" | "invalid_frame" | "model_unavailable") {
    if (this.closed) return;
    if (this.run) this.send("Failure", { code });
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
      if (type !== "Hello" || payload.major !== 1 || payload.maxFrameBytes !== MAX || (payload.required as string[])?.length) throw invalid();
      this.run = frame.run;
      this.generation = frame.generation;
      this.send("Ready", { ...payload, minor: 0, engine, extensions: [] });
      return;
    }
    if (frame.run !== this.run || frame.generation !== this.generation) throw invalid();
    if (type === "Ping") { this.send("Pong", { nonce: payload.nonce }); return; }
    if (type === "Cancel") { this.close(); return; }
    if (!this.base) {
      if (type === "Checkpoint") {
        const part = payload as Chunk;
        this.header ??= part;
        if (part.part !== this.chunks.length || part.checkpointId !== this.run || part.baseId != null ||
          part.totalBytes <= 0 || part.totalBytes > TOTAL || part.parts !== Math.ceil(part.totalBytes / PART) ||
          part.part >= part.parts || part.digest !== this.header.digest || part.through !== this.header.through ||
          part.totalBytes !== this.header.totalBytes) throw invalid();
        const bytes = Buffer.from(part.data, "base64");
        if (bytes.length !== Math.min(PART, part.totalBytes - PART * part.part)) throw invalid();
        this.chunks.push(bytes);
        return;
      }
      if (type !== "StartRun" || !this.header || this.chunks.length !== this.header.parts) throw invalid();
      const bytes = Buffer.concat(this.chunks);
      if (hash(bytes) !== this.header.digest) throw invalid();
      const snapshot = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes)) as Snapshot;
      const config = payload as Start;
      if (snapshot.checkpoint.through !== this.header.through || config.committedThrough !== this.header.through ||
        config.conversationId !== snapshot.checkpoint.conversation_id || config.deadline <= Date.now()) throw invalid();
      this.base = this.run;
      this.header = undefined;
      this.chunks = [];
      this.onStart?.(config, snapshot);
      return;
    }
    if (type === "AddInput") { this.onInput?.(payload as Input); return; }
    const pending = requestId && this.waiting.get(requestId);
    if (!pending) throw invalid();
    if (type === "ToolPending" && pending.type === "ToolResult") return;
    this.waiting.delete(requestId);
    if (type === "Failure") pending.reject(new Error("Core refused request"));
    else if (type !== pending.type || (type === "Ack" && payload.seq !== pending.seq)) throw invalid();
    else pending.resolve(payload);
  }

  async listen(engine: string) {
    let data = Buffer.alloc(0);
    for await (const chunk of process.stdin) {
      data = Buffer.concat([data, chunk]);
      while (data.length >= 4) {
        const size = data.readUInt32BE();
        if (size > MAX || size === 0) throw invalid();
        if (data.length < size + 4) break;
        this.accept(JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(data.subarray(4, size + 4))), engine);
        if (this.closed) return;
        data = data.subarray(size + 4);
      }
    }
    this.close();
  }
}
