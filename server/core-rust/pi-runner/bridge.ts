import { randomUUID } from "node:crypto";
import type { FileEntry } from "@earendil-works/pi-coding-agent";
import type { WorkerEvent } from "./contracts.ts";
import { Refusal } from "./protocol.ts";
import { Pipe, type Call, type Entry, type Input, type MaintenanceOutcome, type Media, type Part, type RecordBody, type Result, type Snapshot, type Start, type SummarySegment } from "./protocol.ts";

type Image = { type: "image"; data: string; mimeType: string };
type Text = { type: "text"; text: string };
export type ProjectedInput = { id: string; hash: string; seq: number; content: (Text | Image)[] };
type Config = Omit<Start, "inputs"> & { dir: string; entries: FileEntry[]; inputs: ProjectedInput[] };
type Source = { call: Call; entryId: string };
type Boundary = {
  seq: number;
  ms: number;
  croppedSegments?: readonly Pick<SummarySegment, "firstEntry" | "lastEntry">[];
};

function check(value: unknown): asserts value {
  if (!value) throw new Error("Invalid session");
}
const marker = (text: string): Text => ({ type: "text", text });
const api = (provider: string) => provider === "anthropic_messages" ? "anthropic-messages" : "openai-completions";

// Keep in sync with SessionEvent::visible. Control records have no SDK entry.
function isKeptEntry(entry: Entry) {
  if (entry.kind === "redaction") return entry.payload.reason !== "deleted" && entry.payload.event_ids.includes(entry.event_id);
  return !["session_start", "branch", "excerpt"].includes(entry.kind);
}

export class Bridge {
  private boundaries = new Map<string, Boundary>();

  boundary(id: string): Boundary | undefined {
    const entry = this.events.get(this.id(id));
    return entry ? { seq: entry.seq, ms: entry.created_ms } : this.boundaries.get(id);
  }

  initialized() { this.pipe.send("Initialized", undefined); }

  config: Config;
  private pipe: Pipe;
  private state: Snapshot;
  private stateAnchor: Snapshot["anchor"];
  private events = new Map<string, Entry>();
  private inputs = new Map<string, Input>();
  private calls = new Map<string, Source>();
  private results = new Map<string, Result>();
  private projected = new Set<string>();
  private ids = new Map<string, string>();
  private offset = 0;
  private serial = Promise.resolve();
  private mediaCount = 0;
  private waitMedia: (() => void)[] = [];
  private edits = new Map<string, string>();
  private revoked = new Set<string>();
  private dirty = false;
  private unknown = false;

  constructor(pipe: Pipe, start: Start, snapshot: Snapshot) {
    this.pipe = pipe;
    this.config = { ...start, entries: [], inputs: [], dir: process.cwd() };
    this.stateAnchor = snapshot.anchor;
    this.state = { ...snapshot, anchor: null, events: [] };
    for (const entry of snapshot.events) {
      if (entry.kind === "handover") {
        const p = entry.payload;
        this.boundaries.set(p.source_first_id, { seq: p.from, ms: p.source_first_ms });
        this.boundaries.set(p.source_last_id, { seq: p.through, ms: p.source_last_ms });
      }
      check(!this.events.has(entry.event_id) && entry.schema_version === 1 && entry.conversation_id === start.conversationId);
      this.events.set(entry.event_id, entry);
      if (entry.kind === "redaction") for (const id of entry.payload.event_ids) this.revoked.add(id);
    }
  }

  // Core validated this chain before persistence. A cut removes the interior events, so
  // retain their order for coverage checks without assigning them the outer from/through.
  private indexCroppedSegments(p: Extract<Entry, { kind: "handover" }>["payload"]) {
    const segments = p.segments;
    if (p.episode || !segments?.length || segments[0].firstEntry !== p.source_first_id
      || segments.at(-1)?.lastEntry !== p.source_last_id
      || this.boundaries.get(p.source_first_id)?.seq !== p.from
      || this.boundaries.get(p.source_last_id)?.seq !== p.through) return;
    const ids = new Set<string>();
    let previousIndex = 0;
    let previousKnown: { seq: number; position: number } | undefined;
    for (const seg of segments) {
      if (!seg.id.trim() || !seg.body.trim() || !(seg.index > previousIndex)) return;
      previousIndex = seg.index;
      for (const id of new Set([seg.firstEntry, seg.lastEntry])) {
        if (!id || ids.has(id) || this.events.has(id)) return;
        ids.add(id);
        // Older handovers may still provide exact intermediate boundaries.
        const known = this.boundaries.get(id);
        if (known) {
          if (previousKnown && known.seq - previousKnown.seq < ids.size - previousKnown.position) return;
          previousKnown = { seq: known.seq, position: ids.size };
        }
      }
    }
    const croppedSegments = segments.map(({ firstEntry, lastEntry }) => ({ firstEntry, lastEntry }));
    for (const id of ids) {
      const known = this.boundaries.get(id);
      if (known) known.croppedSegments = croppedSegments;
    }
  }

  private async image(media: Media): Promise<Image | Text> {
    if (this.mediaCount >= 4) await new Promise<void>(resolve => this.waitMedia.push(resolve));
    else this.mediaCount++;
    try {
      return await this.read(media);
    } catch (error) {
      if (error instanceof Refusal && error.message === "media_unavailable") return marker("[图片已过期]");
      throw error;
    } finally {
      const next = this.waitMedia.shift();
      if (next) next();
      else this.mediaCount--;
    }
  }

  private async read(media: Media): Promise<Image> {
    check(["image/png", "image/jpeg", "image/webp"].includes(media.mime));
    const parts = [];
    for (let offset = 0; offset <= 32 * 1024 * 1024;) {
      const limit = Math.min(256 * 1024, this.pipe.part);
      const part = await this.pipe.request<{ offset: number; data: string; eof: boolean }>(
        "MediaRead", { attachmentRef: media.attachmentRef, offset, limit }, "MediaChunk");
      check(part.offset === offset);
      const bytes = Buffer.from(part.data, "base64");
      check((bytes.length > 0 || (part.eof && offset > 0)) && bytes.length <= limit && offset + bytes.length <= 32 * 1024 * 1024);
      parts.push(bytes);
      offset += bytes.length;
      if (part.eof) return { type: "image", data: Buffer.concat(parts).toString("base64"), mimeType: media.mime };
    }
    throw new Error("Media limit");
  }

  private async content(parts: Part[]) {
    return Promise.all(parts.map(part => part.type === "text" ? marker(part.text) : this.image(part)));
  }

  async input(item: Input): Promise<ProjectedInput | undefined> {
    check(this.config.mode !== "maintain" && item.eventId && item.requestHash);
    const prior = this.inputs.get(item.eventId);
    check(!this.revoked.has(item.eventId) && (prior || !this.events.has(item.eventId)));
    if (prior) {
      check(item.requestHash === prior.requestHash && item.seq === prior.seq && JSON.stringify(item.content) === JSON.stringify(prior.content));
      return;
    }
    this.inputs.set(item.eventId, item);
    const ids = this.state.checkpoint.pending_input_ids;
    if (!ids.includes(item.eventId)) ids.push(item.eventId);
    return { id: item.eventId, hash: item.requestHash, seq: item.seq, content: await this.content(item.content) };
  }

  private async resultContent(result: Result, includeMedia = true) {
    const images = includeMedia ? await Promise.all(result.media.map(media => this.image(media))) : [];
    const body = result.outcome === "succeeded" ? result.result : { outcome: result.outcome, result: result.result };
    return [marker(JSON.stringify(body)), ...images];
  }

  private async restore(entry: Entry, parentId: string | null, path: Entry[]): Promise<FileEntry | undefined> {
    const id = entry.event_id, timestamp = entry.created_ms;
    const base = { id, parentId, timestamp: new Date(timestamp).toISOString() };
    this.projected.add(id);
    if (entry.kind === "session_start") return { type: "session", id, version: 3, timestamp: base.timestamp, cwd: this.config.dir };
    if (entry.kind === "branch") return;
    if (entry.kind === "redaction") {
      if (!entry.payload.event_ids.includes(id) || entry.payload.reason === "deleted") return;
      return { ...base, type: "custom_message", customType: "nex.redaction", display: false,
        content: entry.payload.reason === "forgotten" ? "[已遗忘]" : "[已替换]" };
    }
    if (entry.kind === "notice") {
      const role = entry.payload.role;
      return { ...base, type: "custom_message", customType: "nex.history", display: false,
        content: JSON.stringify({ historical: true, ref: entry.source_ref ?? id, role,
          content: entry.payload.content.map(part => part.type === "text" ? part.text : "[图片]").join("") }) };
    }
    if (entry.kind === "input") {
      const { content, input_seq: seq, request_hash: hash, delivery } = entry.payload;
      this.inputs.set(id, { eventId: id, seq, requestHash: hash, content, delivery });
      return { ...base, type: "custom_message", customType: "nex.input", content: await this.content(this.edits.has(id) ? content.filter(p => p.type === "text") : content),
        display: false, details: { inputId: id, seq, hash } };
    }
    if (entry.kind === "assistant" || entry.kind === "tool_request") {
      const blocks = entry.kind === "assistant" ? entry.payload.content : [{ ...entry.payload, type: "tool_request" as const }];
      const content = blocks.map(part => {
        if (part.type === "text") return marker(part.text);
        check(part.type === "tool_request" && !this.calls.has(part.callId));
        this.calls.set(part.callId, { call: part, entryId: id });
        return { type: "toolCall" as const, id: part.providerId, name: part.name, arguments: part.arguments };
      });
      return { ...base, type: "message", message: { role: "assistant", timestamp, content,
        api: api(this.config.apiProtocol), provider: "nex", model: this.config.model,
        stopReason: content.some(p => p.type === "toolCall") ? "toolUse" : "stop",
        usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } } } };
    }
    if (entry.kind === "tool_result") {
      const result = entry.payload, source = this.calls.get(result.callId);
      check(source && !this.results.has(result.callId));
      this.results.set(result.callId, result);
      return { ...base, type: "message", message: { role: "toolResult", timestamp, toolCallId: source.call.providerId,
        toolName: source.call.name, content: await this.resultContent(result, !this.edits.has(id)), isError: result.outcome !== "succeeded" } };
    }
    if (entry.kind === "handover") {
      const { source_first_id, source_last_id, keep_from, summary, segments, checkpoint, episode } = entry.payload;
      return { ...base, type: "compaction", summary, firstKeptEntryId: this.id(keep_from), tokensBefore: 0,
        details: {
          checkpoint,
          episode,
          sourceFirst: source_first_id,
          sourceLast: source_last_id,
          ...(Array.isArray(segments) && segments.length > 0 ? { segments } : {}),
        } };
    }
    if (entry.kind === "excerpt") {
      if (this.edits.get(entry.payload.target_id) !== id) return;
      return { ...base, type: "context_edit", targetId: this.id(entry.payload.target_id), replacement: { content: await this.content(entry.payload.content) } };
    }
    check(entry.kind === "summary");
    const { through, content } = entry.payload;
    const firstKeptEntryId = path.find(e => (this.stateAnchor?.summary_id === id || e.seq > through) &&
      e.seq < entry.seq && isKeptEntry(e))?.event_id ?? id;
    return { ...base, type: "compaction", summary: content.map(part => part.type === "text" ? part.text : part.type === "media" ? "[图片]" : "").join(""),
      firstKeptEntryId: this.id(firstKeptEntryId), tokensBefore: 0 };
  }

  async load(start: Start) {
    const cp = this.state.checkpoint;
    const path: Entry[] = [];
    const anchor = this.stateAnchor;
    for (let id: string | null = cp.branch_head; id && id !== anchor?.parent_id;) {
      const entry = this.events.get(id);
      check(entry && (!path.length || path.at(-1)!.seq > entry.seq));
      path.push(entry);
      id = entry.parent_id;
    }
    path.reverse();
    if (anchor) {
      check(anchor.through === cp.through && anchor.privacy_epoch === cp.privacy_epoch && anchor.branch_id === cp.branch_id &&
        path[0]?.event_id === anchor.first_id && path[0].seq > anchor.parent_seq && path[0].parent_id === anchor.parent_id &&
        cp.summary_id === anchor.summary_id && path.some(e => e.event_id === anchor.summary_id && e.seq === anchor.summary_seq &&
          (e.kind === "handover" || e.kind === "summary")));
      this.config.entries.push({ type: "session", version: 3, id: cp.conversation_id, timestamp: new Date(0).toISOString(), cwd: this.config.dir });
    } else check(path[0]?.kind === "session_start");
    // Even an uncut import fixture must not trigger reads for covered pictures.
    const at = path.findLastIndex(e => e.kind === "handover" || e.kind === "summary");
    const summary = path[at];
    let begin = 0;
    if (summary?.kind === "handover") {
      const keep = summary.payload.keep_from;
      begin = path.findIndex(e => e.event_id === keep);
      check(begin >= 0 && begin <= at);
      if (anchor && summary.event_id === anchor.summary_id && summary.payload.through <= anchor.parent_seq) {
        this.indexCroppedSegments(summary.payload);
      }
    } else if (!anchor && summary?.kind === "summary") begin = path.findIndex(e => e.seq > summary.payload.through);
    const visible = path.filter((entry, index) => index >= begin || entry.kind === "session_start");
    if (summary?.kind === "handover") summary.payload.keep_from = visible.find(isKeptEntry)?.event_id ?? summary.event_id;
    for (const entry of visible) if (entry.kind === "excerpt") this.edits.set(entry.payload.target_id, entry.event_id);
    let parent: string | null = null;
    for (const [index, entry] of visible.entries()) {
      const restored = await this.restore(entry, parent, visible);
      if (!restored) continue;
      const previous = this.config.entries.at(-1);
      if (entry.kind === "tool_request" && visible[index - 1]?.kind === "assistant" &&
          previous?.type === "message" && previous.message.role === "assistant" && !previous.message.content.some(p => p.type === "toolCall") &&
          restored.type === "message" && restored.message.role === "assistant") {
        this.ids.set(entry.event_id, previous.id);
        previous.message.content.push(...restored.message.content);
        if (restored.message.stopReason === "toolUse") previous.message.stopReason = "toolUse";
        continue;
      }
      this.config.entries.push(restored);
      if (restored.type !== "session") parent = restored.id;
    }
    if (start.mode === "maintain") {
      this.state.applied_input_ids = [];
      this.state.consumed_input_ids = [];
      check(start.maintainReason && !start.inputs.length && !cp.pending_call_ids.length);
      return true;
    }
    const live = new Set([...(start.taskInputIds ?? []), ...start.inputs.map(item => item.eventId)]);
    const last = path.at(-1);
    if (live.size && [...live].every(id => this.state.consumed_input_ids.includes(id)) && last?.kind === "assistant") {
      this.initialized();
      await this.finish(last.payload.content.filter(p => p.type === "text"));
      return false;
    }
    this.state.applied_input_ids = [...live].filter(id => this.inputs.has(id));
    this.state.consumed_input_ids = [];
    this.state.progress_length = 0;
    for (const [callId] of this.calls) {
      if (this.results.has(callId)) continue;
      check(cp.pending_call_ids.includes(callId));
      const result = await this.pipe.request<Result>("ToolLookup", { callId }, "ToolResult");
      check(result.callId === callId);
      this.requireKnown(result);
      const event = this.append(randomUUID(), { kind: "tool_result", payload: result });
      const restored = await this.restore(event, parent, path);
      check(restored);
      this.config.entries.push(restored);
      parent = restored.id;
      cp.pending_call_ids = cp.pending_call_ids.filter(id => id !== callId);
    }
    check(!cp.pending_call_ids.length);
    for (const item of start.inputs) {
      const input = await this.input(item);
      if (input) this.config.inputs.push(input);
    }
    return true;
  }

  private append(id: string, body: RecordBody): Entry {
    const cp = this.state.checkpoint;
    check(!this.events.has(id));
    const entry: Entry = { event_id: id, seq: ++cp.through, parent_id: cp.branch_head, conversation_id: cp.conversation_id,
      schema_version: 1, source_ref: null, created_ms: Date.now(), ...body };
    cp.branch_head = id;
    this.events.set(id, entry);
    this.state.events.push(entry);
    this.dirty = true;
    return entry;
  }

  private id(id: string) { return this.ids.get(id) ?? id; }

  private capture(entries: FileEntry[]) {
    const cp = this.state.checkpoint;
    const removed = new Set(entries.flatMap(e => e.type === "context_edit" && e.replacement === null ? [e.targetId] : []));
    for (const item of entries) {
      if (item.type === "session" || this.projected.has(item.id) || removed.has(item.id)) continue;
      this.projected.add(item.id);
      if (item.type === "custom_message" && item.customType === "nex.input") {
        const id = (item.details as { inputId: string }).inputId, input = this.inputs.get(id);
        check(input);
        this.ids.set(item.id, id);
        this.append(id, { kind: "input", payload: { input_seq: input.seq, request_hash: input.requestHash,
          delivery: input.delivery, content: input.content } });
        this.state.applied_input_ids.push(id);
      } else if (item.type === "message" && item.message.role === "assistant") {
        if (["error", "aborted"].includes(item.message.stopReason) || (item.message.stopReason === "length" && !item.message.usage.output)) continue;
        const content: Extract<RecordBody, { kind: "assistant" }>["payload"]["content"] = [];
        for (const part of item.message.content) {
          if (part.type === "text") content.push(marker(part.text));
          if (part.type === "toolCall") {
            const call = { callId: randomUUID(), providerId: part.id, name: part.name, arguments: part.arguments };
            this.calls.set(call.callId, { entryId: item.id, call });
            cp.pending_call_ids.push(call.callId);
            content.push({ type: "tool_request", ...call });
          }
        }
        this.append(item.id, { kind: "assistant", payload: { content } });
      } else if (item.type === "message" && item.message.role === "toolResult") {
        const msg = item.message;
        const source = [...this.calls.values()].findLast(s => s.call.providerId === msg.toolCallId && cp.pending_call_ids.includes(s.call.callId));
        check(source);
        const callId = source.call.callId;
        const detail = msg.content.flatMap(part => part.type === "text" ? [part.text] : []).join(" ");
        const error = /steer|skipped|interrupt/i.test(detail) ? "skipped_by_input"
          : /truncat|length/i.test(detail) ? "truncated" : /not found|unknown tool/i.test(detail) ? "unknown_tool" : "invalid_arguments";
        const result: Result = this.results.get(callId) ?? { callId, outcome: "validation_failed", media: [], result: { error } };
        cp.pending_call_ids = cp.pending_call_ids.filter(id => id !== callId);
        this.append(item.id, { kind: "tool_result", payload: result });
      } else if (item.type === "compaction") {
        const details = item.details as {
          sourceFirst: string;
          sourceLast: string;
          checkpoint: string;
          episode?: string;
          segments?: SummarySegment[];
        };
        const first = this.boundary(details.sourceFirst), last = this.boundary(details.sourceLast);
        check(first && last && first.seq <= last.seq);
        const mappedSegments = Array.isArray(details.segments) && details.segments.length > 0
          ? details.segments.map((seg) => ({
              ...seg,
              firstEntry: this.id(seg.firstEntry),
              lastEntry: this.id(seg.lastEntry),
            }))
          : undefined;
        this.append(item.id, { kind: "handover", payload: {
          from: first.seq, through: last.seq, summary: item.summary,
          ...(mappedSegments ? { segments: mappedSegments } : {}),
          source_first_id: this.id(details.sourceFirst), source_first_ms: first.ms,
          source_last_id: this.id(details.sourceLast), source_last_ms: last.ms,
          checkpoint: details.checkpoint, episode: details.episode, keep_from: this.id(item.firstKeptEntryId) } });
        cp.summary_id = item.id;
      } else if (item.type === "context_edit" && item.replacement) {
        const target = this.events.get(this.id(item.targetId));
        if (!target) continue;
        const raw = item.replacement.content;
        const content = typeof raw === "string" ? [marker(raw)] : raw.flatMap(part => part.type === "text" ? [marker(part.text)] : []);
        this.append(item.id, { kind: "excerpt", payload: { target_id: target.event_id, content } });
      }
    }
  }

  notify(event: WorkerEvent) {
    if (event.type === "delta" && event.text) {
      this.pipe.send("TextDelta", { offset: this.offset, text: event.text });
      this.offset += event.text.length;
    } else if (event.type === "snapshot" && event.invokeId) {
      this.pipe.send("Usage", this.usage(event));
    }
  }

  private usage(event: WorkerEvent) {
    const {
      invokeId, purpose = "answer", modelStatus: status, inputTokens, outputTokens, estimatedTokens,
      cacheRead = 0, cacheWrite = 0, firstValidTextMs, contextPrepMs, emptyHeartbeatCount,
    } = event;
    return {
      invokeId,
      purpose,
      status,
      inputTokens,
      outputTokens,
      estimatedTokens,
      cacheRead,
      cacheWrite,
      ...(firstValidTextMs !== undefined ? { firstValidTextMs } : {}),
      ...(contextPrepMs !== undefined ? { contextPrepMs } : {}),
      ...(emptyHeartbeatCount !== undefined ? { emptyHeartbeatCount } : {}),
    };
  }

  private requireKnown(result: Result) {
    if (result.outcome === "unknown") {
      this.unknown = true;
      this.pipe.fail("unknown_effect");
      throw new Error("Unknown effect");
    }
  }

  private finish(
    output: Text[],
    meta?: {
      maintenanceOutcome?: MaintenanceOutcome;
      contextEstimate?: number;
      contextWindow?: number;
      preparedDeferredReason?: string;
    },
  ) {
    return this.pipe.request("Finish", {
      output,
      consumedInputIds: this.state.consumed_input_ids,
      progressLength: this.state.progress_length,
      ...(meta?.maintenanceOutcome ? { maintenanceOutcome: meta.maintenanceOutcome } : {}),
      ...(meta?.contextEstimate !== undefined ? { contextEstimate: meta.contextEstimate } : {}),
      ...(meta?.contextWindow !== undefined ? { contextWindow: meta.contextWindow } : {}),
      ...(meta?.preparedDeferredReason ? { preparedDeferredReason: meta.preparedDeferredReason } : {}),
    }, "Ack");
  }

  async tool(providerId: string, entryId: string, entries: FileEntry[]) {
    await this.rpc({ type: "snapshot", entries });
    const source = [...this.calls.values()].find(s => s.entryId === entryId && s.call.providerId === providerId);
    check(source);
    const result = await this.pipe.request<Result>("ToolIntent", { entryId, proposal: source.call }, "ToolResult");
    check(result.callId === source.call.callId);
    this.results.set(result.callId, result);
    this.requireKnown(result);
    return { content: await this.resultContent(result), details: { source: "core" }, isError: result.outcome !== "succeeded" };
  }

  async rpc(event: WorkerEvent): Promise<unknown> {
    check(!this.unknown);
    // Tools may run concurrently. Serialize only the append/commit boundary.
    if (event.entries || event.type === "done") {
      this.serial = this.serial.then(async () => {
        if (event.entries) this.capture(event.entries);
        if (event.type === "done") {
          this.state.consumed_input_ids = this.state.applied_input_ids.filter(id => event.inputs?.includes(id));
          const cp = this.state.checkpoint;
          cp.pending_input_ids = cp.pending_input_ids.filter(id => !this.state.consumed_input_ids.includes(id));
          this.state.progress_length = event.progressLength ?? 0;
          this.dirty = true;
        }
        if (!this.dirty) return;
        await this.pipe.save(this.state);
        this.state.events = [];
        this.dirty = false;
      });
      await this.serial;
    }
    switch (event.type) {
      case "request": return this.pipe.request("ModelPermitRequest", { purpose: event.purpose, model: this.config.model,
        maxTokens: this.config.maxOutputTokens }, "ModelPermit");
      case "done": return this.finish(event.text ? [marker(event.text)] : [], {
        maintenanceOutcome: event.maintenanceOutcome,
        contextEstimate: event.contextEstimate,
        contextWindow: event.contextWindow,
        preparedDeferredReason: event.preparedDeferredReason,
      });
      case "snapshot": return event.invokeId ? this.pipe.request("Usage", this.usage(event), "Ack") : { saved: true };
      case "handover_context": {
        const coveredIds = event.coveredIds?.map(id => this.id(id)) ?? [];
        return this.pipe.request("HandoverContext", { coveredIds }, "HandoverInfo");
      }
      case "handover_discard": return this.pipe.request("HandoverDiscard", undefined, "Ack");
      case "compact": {
        const {
          compactMode, firstEntry, lastEntry, startedAt, endedAt, gatheredAt, isEpisodeBoundary, contextTokens,
          originalTokens, text, invokeId, notesSnapshot, durationMs, checkpointId, strategy, savedTokens, batchScalePct,
          segments, ruleRevision, decisionReason, compactTrace,
        } = event;
        check(firstEntry && lastEntry);
        const mappedSegments = Array.isArray(segments) && segments.length > 0
          ? segments.map((seg) => ({
              ...seg,
              firstEntry: this.id(seg.firstEntry),
              lastEntry: this.id(seg.lastEntry),
            }))
          : undefined;
        return this.pipe.request("Compact", {
          compactMode,
          firstEntry: this.id(firstEntry),
          lastEntry: this.id(lastEntry),
          startedAt: this.boundary(firstEntry)?.ms ?? startedAt,
          endedAt: this.boundary(lastEntry)?.ms ?? endedAt,
          gatheredAt,
          isEpisodeBoundary,
          contextTokens,
          originalTokens,
          ...(compactMode === "record_failure" ? { failure: text, ...(compactTrace ? { compactTrace } : {}) } : { text }),
          invokeId,
          notesSnapshot,
          durationMs,
          ...(checkpointId !== undefined ? { checkpointId } : {}),
          ...(strategy !== undefined ? { strategy } : {}),
          ...(savedTokens !== undefined ? { savedTokens } : {}),
          ...(batchScalePct !== undefined ? { batchScalePct } : {}),
          ...(mappedSegments ? { segments: mappedSegments } : {}),
          ...(ruleRevision !== undefined ? { ruleRevision } : {}),
          ...(decisionReason !== undefined ? { decisionReason } : {}),
        }, compactMode === "activate" || compactMode === "activate_prepared" ? "Activated" : "Ack");
      }
      default: throw new Error("Invalid operation");
    }
  }
}
