// Codex's non-blocking question tool, `request_user_input_async`, as NexBot
// question cards. The model calls it with `{questions: [{title, options?}]}`;
// the call returns `{"accepted":true}` at once and the turn may go on or end.
// The person's choice reaches the model later as an ordinary user message that
// the Codex app writes in a fixed envelope:
//
//   <send_user_message_question_reply>
//   [{"questionItemId":"[\"request_user_input_async\",\"call_…\",0]","question":"…","answer":"…"}]
//   </send_user_message_question_reply>
//
// Nothing tells a client that such a question is waiting except the session
// file, so this reads the end of a Codex rollout when the session changes and
// keeps one card open for every question that no later user message answered.
// Answering a card sends the same envelope the Codex app sends.
import { createHash } from "node:crypto";
import { open, type FileHandle } from "node:fs/promises";
import { CLI_LIMITS, SUMMARY_MAX, isAgentMessagePrompt, type CliRequestQuestion, type CliSessionRef, type DeviceCliMessage } from "../../../shared/cli-agents.ts";

export const CODEX_ASYNC_QUESTION_TOOL = "request_user_input_async";
const REPLY_OPEN = "<send_user_message_question_reply>";
const REPLY_CLOSE = "</send_user_message_question_reply>";
/** Messages the CLI or nex_bot writes as `user` that are not the person speaking. */
const NOT_THE_PERSON = /^\s*(<environment_context>|<user_instructions>|<turn_aborted>|<permissions instructions>|# AGENTS\.md instructions|<INSTRUCTIONS>|<subagent_notification>|<!-- nexagent-team:)/;
const READ_CHUNK = 256 * 1024;
const MAX_RECORD = 4 * 1024 * 1024;
/** A question older than this gets no card. */
export const CODEX_QUESTION_MAX_AGE_MS = 24 * 3_600_000;
/** A card stays open this long (Core caps device requests at two hours). */
const CARD_TTL_MS = 2 * 3_600_000;
const HANDLED_KEEP = 500;
// On cold start also look behind the newest turn boundary for calls that
// Core may still hold. Never truncate the live turn to meet this budget.
const RECOVERY_BYTES = 8 * 1024 * 1024;

type Rec = Record<string, unknown>;
const isRec = (value: unknown): value is Rec => typeof value === "object" && value !== null && !Array.isArray(value);
const str = (value: unknown): string => (typeof value === "string" ? value.trim() : "");

/** `text` cut to `max` UTF-16 units without splitting a surrogate pair (items.ts imports this module, so not from there). */
function clipUnits(text: string, max: number): string {
  if (text.length <= max) return text;
  let end = max;
  const code = text.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  return text.slice(0, end);
}

/** One question as the card shows it, with the title the reply must repeat. */
export interface CodexQuestionEntry {
  /** the card's question text: the title, made unique and clipped to what Core accepts */
  card: CliRequestQuestion;
  /** the title exactly as the model wrote it */
  title: string;
  /** the protocol's own id for the question (the blocking tool's `id`), when it has one */
  id?: string;
}

export interface CodexAsyncQuestion {
  callId: string;
  /** epoch ms of the call */
  ts: number;
  entries: CodexQuestionEntry[];
}

function optionOf(value: unknown): CliRequestQuestion["options"][number] | null {
  if (typeof value === "string") {
    const label = clipUnits(value.trim(), CLI_LIMITS.requestOption);
    return label ? { label } : null;
  }
  if (!isRec(value)) return null;
  const label = clipUnits(str(value.label) || str(value.title) || str(value.text), CLI_LIMITS.requestOption);
  if (!label) return null;
  const description = clipUnits(str(value.description), CLI_LIMITS.requestDescription);
  return description ? { label, description } : { label };
}

/** The questions of a `request_user_input_async` call, or null when none can be asked. Accepts the
 * documented `{title, options: string[]}` and the `{question, header, options: [{label, description}]}`
 * shape of the blocking tool, so either reads the same. */
export function parseCodexAsyncQuestions(input: unknown): CodexQuestionEntry[] | null {
  let value = input;
  if (typeof value === "string") {
    try {
      value = JSON.parse(value);
    } catch {
      return null;
    }
  }
  if (!isRec(value) || !Array.isArray(value.questions)) return null;
  const entries: CodexQuestionEntry[] = [];
  const used = new Set<string>();
  for (const raw of value.questions) {
    if (!isRec(raw)) continue;
    const title = str(raw.title) || str(raw.question);
    if (!title) continue;
    const base = clipUnits(title, CLI_LIMITS.requestQuestion);
    // the card answers by question text, so two equal titles need telling apart
    let text = base;
    for (let n = 2; used.has(text) || text === "__proto__"; n++) text = `${clipUnits(base, CLI_LIMITS.requestQuestion - 6)} (${n})`;
    used.add(text);
    const options: CliRequestQuestion["options"] = [];
    const labels = new Set<string>();
    for (const rawOption of Array.isArray(raw.options) ? raw.options : []) {
      const option = optionOf(rawOption);
      if (!option || labels.has(option.label)) continue;
      labels.add(option.label);
      options.push(option);
      if (options.length === CLI_LIMITS.requestOptions) break;
    }
    const header = clipUnits(str(raw.header), CLI_LIMITS.requestOption);
    entries.push({
      title,
      ...(typeof raw.id === "string" && raw.id ? { id: raw.id } : {}),
      card: { question: text, ...(header ? { header } : {}), options, ...(raw.multiSelect === true ? { multiSelect: true } : {}) },
    });
    if (entries.length === CLI_LIMITS.requestQuestions) break;
  }
  return entries.length ? entries : null;
}

export interface CodexQuestionReplyEntry {
  callId: string;
  index: number;
  question: string;
  answer: string;
}

/** The text the Codex app sends for answers to one call. */
export function codexQuestionReply(callId: string, entries: readonly CodexQuestionEntry[], answers: Readonly<Record<string, string>>): string {
  const rows: Array<{ questionItemId: string; question: string; answer: string }> = [];
  entries.forEach((entry, index) => {
    const answer = answers[entry.card.question]?.trim();
    if (!answer) return;
    rows.push({ questionItemId: JSON.stringify([CODEX_ASYNC_QUESTION_TOOL, callId, index]), question: entry.title, answer });
  });
  return `${REPLY_OPEN}\n${JSON.stringify(rows)}\n${REPLY_CLOSE}\n`;
}

/** The answers in a reply envelope, or null when the text is not one. */
export function parseCodexQuestionReply(text: string): CodexQuestionReplyEntry[] | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith(REPLY_OPEN)) return null;
  const end = trimmed.lastIndexOf(REPLY_CLOSE);
  const body = trimmed.slice(REPLY_OPEN.length, end < 0 ? undefined : end).trim();
  let rows: unknown;
  try {
    rows = JSON.parse(body);
  } catch {
    return [];
  }
  if (!Array.isArray(rows)) return [];
  const out: CodexQuestionReplyEntry[] = [];
  for (const row of rows) {
    if (!isRec(row)) continue;
    let id: unknown;
    try {
      id = typeof row.questionItemId === "string" ? JSON.parse(row.questionItemId) : undefined;
    } catch {
      id = undefined;
    }
    if (!Array.isArray(id) || id[0] !== CODEX_ASYNC_QUESTION_TOOL || typeof id[1] !== "string" || !id[1].trim() ||
        !Number.isSafeInteger(id[2]) || id[2] < 0 || !str(row.answer)) continue;
    const [, callId, index] = id;
    out.push({ callId, index, question: typeof row.question === "string" ? row.question : "", answer: typeof row.answer === "string" ? row.answer : "" });
  }
  return out;
}

function userText(payload: Rec): string {
  const parts = Array.isArray(payload.content) ? payload.content : [];
  const texts: string[] = [];
  for (const part of parts) if (isRec(part) && typeof part.text === "string") texts.push(part.text);
  return texts.join("\n\n");
}

function timeOf(record: Rec): number {
  const ts = typeof record.timestamp === "string" ? Date.parse(record.timestamp) : NaN;
  return Number.isFinite(ts) ? ts : 0;
}

type QuestionChange = CodexAsyncQuestion | { answered: string[] } | "clear";

function questionChange(line: string): QuestionChange | null {
  if (!line.includes(CODEX_ASYNC_QUESTION_TOOL) && !/"(?:user|user_message|UserMessage|turn_aborted|thread_rolled_back|task_started|turn_started)"/.test(line)) return null;
  let record: unknown;
  try { record = JSON.parse(line); } catch { return null; }
  if (!isRec(record) || !isRec(record.payload)) return null;
  const payload = record.payload;
  if (record.type === "event_msg") {
    // Completion alone leaves an async question answerable. Cancellation or a new turn invalidates it.
    if (["turn_aborted", "thread_rolled_back", "task_started", "turn_started"].includes(str(payload.type))) return "clear";
    if (payload.type === "user_message") return userChange(str(payload.message));
    if (payload.type === "item_completed" && isRec(payload.item) && payload.item.type === "UserMessage") return userChange(userText(payload.item));
    return null;
  }
  if (record.type !== "response_item") return null;
  if (payload.type === "function_call" && payload.name === CODEX_ASYNC_QUESTION_TOOL) {
    const callId = str(payload.call_id);
    const entries = callId ? parseCodexAsyncQuestions(payload.arguments) : null;
    if (callId && entries) return { callId, ts: timeOf(record), entries };
  } else if (payload.type === "message" && payload.role === "user") {
    return userChange(userText(payload));
  }
  return null;
}

function userChange(text: string): QuestionChange | null {
  if (text.trimStart().startsWith("<turn_aborted>")) return "clear";
  const reply = parseCodexQuestionReply(text);
  if (reply) return { answered: reply.map(row => row.callId) };
  return text.trim() && !isAgentMessagePrompt(text) && !NOT_THE_PERSON.test(text) ? "clear" : null;
}

function applyChanges(previous: CodexAsyncQuestion[], changes: (QuestionChange | null)[]) {
  const pending = new Map(previous.map(q => [q.callId, q]));
  const retired = new Set<string>();
  for (const change of changes) {
    if (!change) continue;
    if (change === "clear") {
      for (const id of pending.keys()) retired.add(id);
      pending.clear();
    } else if ("answered" in change) {
      for (const id of change.answered) if (pending.delete(id)) retired.add(id);
    } else if (!retired.has(change.callId)) {
      pending.set(change.callId, change);
    }
  }
  return { questions: [...pending.values()], retired };
}

export function pendingCodexQuestions(lines: readonly string[]): CodexAsyncQuestion[] {
  return applyChanges([], lines.map(questionChange)).questions;
}

interface QuestionCursor {
  file: string;
  dev: number;
  ino: number;
  offset: number;
  anchor: string;
}

async function readBlock(handle: FileHandle, start: number, end: number): Promise<Buffer> {
  const buf = Buffer.allocUnsafe(end - start);
  for (let offset = 0; offset < buf.length;) {
    const { bytesRead } = await handle.read(buf, offset, buf.length - offset, start + offset);
    if (!bytesRead) throw new Error("Codex rollout changed during read");
    offset += bytesRead;
  }
  return buf;
}

async function anchorAt(handle: FileHandle, offset: number): Promise<string> {
  return createHash("sha256").update(await readBlock(handle, Math.max(0, offset - 128), offset)).digest("hex");
}

/** A missing call in a sliding tail is not a reply. Walk new records backwards to the last
 * human message or our previous newline; on restart or rewrite rediscover the open calls. */
async function readChanges(file: string, oldest: number, previous?: QuestionCursor, floor = 0) {
  const handle = await open(file, "r");
  try {
    const { size, dev, ino } = await handle.stat();
    if (size < floor) throw new Error("Codex rollout precedes launch");
    const append = previous?.file === file && previous.dev === dev && previous.ino === ino && previous.offset >= floor &&
      size >= previous.offset && await anchorAt(handle, previous.offset) === previous.anchor;
    const from = append ? previous.offset : floor;
    const changes: QuestionChange[] = [];
    let boundary: number | undefined;
    let offset = from;
    let end = size;
    let carry: Buffer | null = Buffer.alloc(0);
    scan: while (end > from) {
      const start = Math.max(from, end - READ_CHUNK);
      const chunk = await readBlock(handle, start, end);
      let right = chunk.length;
      while (right > 0) {
        const nl = chunk.lastIndexOf(10, right - 1);
        const part = chunk.subarray(nl + 1, right);
        if (carry) carry = part.length + carry.length > MAX_RECORD ? null : carry.length ? Buffer.concat([part, carry]) : part;
        if (nl < 0) break;
        if (offset === from) offset = start + nl + 1;
        if (!append && carry) {
          const stamp = /^\s*\{\s*"timestamp"\s*:\s*"([^"]+)"/.exec(carry.toString("utf8", 0, 80))?.[1];
          if (stamp && Date.parse(stamp) < oldest) break scan;
        }
        if (boundary !== undefined && boundary - (start + nl + 1) > RECOVERY_BYTES) break scan;
        // Earlier calls are all superseded. Skip unrelated history without
        // decoding large tool outputs or parsing user messages.
        const change = carry && (boundary === undefined || carry.includes(CODEX_ASYNC_QUESTION_TOOL))
          && questionChange(carry.toString("utf8"));
        if (change) changes.push(change);
        if (change === "clear") {
          if (append) break scan;
          boundary ??= start + nl + 1;
        }
        carry = Buffer.alloc(0);
        right = nl;
      }
      end = start;
    }
    if (end === from && carry?.length && offset > from) {
      const change = questionChange(carry.toString("utf8"));
      if (change) changes.push(change);
    }
    const cursor = { file, dev, ino, offset, anchor: await anchorAt(handle, offset) };
    return { cursor, append, changes: changes.reverse(), complete: offset === size };
  } finally {
    await handle.close();
  }
}

// ---------------------------------------------------------------------------
// Cards

export class CodexQuestionError extends Error {
  constructor(readonly code: "not_found" | "invalid", message?: string) {
    super(message ?? code);
  }
}

export interface CodexQuestionsOptions {
  /** Capture the launch before reading. Undefined means ordinary session, null means defer until verified. */
  workerLaunch?(ref: CliSessionRef, file: string): { offset: number; since: number; bindingId: string; current: () => boolean } | undefined | null;
  emit(message: DeviceCliMessage): boolean;
  linked(): boolean;
  now?(): number;
  /** test seam: the rollout's last lines */
  readTail?(file: string): Promise<string[]>;
  log?(message: string): void;
}

interface OpenCard {
  id: string;
  ref: CliSessionRef;
  question: CodexAsyncQuestion;
  message: Extract<DeviceCliMessage, { type: "cli.request" }>;
  /** Core may already have this stable ID after a cold rollout read. */
  knownToCore: boolean;
}

/** The card id of one call: stable, so a re-read or a restart announces the same card and Core keeps one. */
export function codexQuestionId(ref: CliSessionRef, callId: string): string {
  const id = "codex-ask:" + ref.slice(ref.indexOf(":") + 1) + ":" + callId;
  // Preserve existing IDs, but never collapse two long calls with the same prefix.
  return id.length <= CLI_LIMITS.requestId ? id : "codex-ask:" + createHash("sha256").update(id).digest("hex");
}

export class CodexQuestions {
  private readonly open = new Map<string, OpenCard>();
  private readonly cursors = new Map<CliSessionRef, QuestionCursor>();
  /** cards answered or dismissed here; a later read must not raise them again */
  private readonly handled = new Set<string>();
  // Successful socket writes are not a Core acknowledgement. Replay a bounded
  // window of terminal observations, never the actual answer.
  private readonly terminal = new Set<string>();
  /** reads in flight per session, and whether another read was asked for meanwhile */
  private readonly reading = new Map<CliSessionRef, { again: boolean; file: string; done: Promise<boolean> }>();
  /** closes Core did not hear because the link was down; deduped by id and flushed on relink() */
  private readonly unsent = new Map<string, "terminal" | "gone" | "timeout">();

  constructor(private readonly options: CodexQuestionsOptions) {}

  private now(): number {
    return (this.options.now ?? Date.now)();
  }

  owns(id: string): boolean {
    const card = this.open.get(id);
    if (!card) return false;
    if (this.now() < card.message.expiresAt) return true;
    this.close(card, "timeout");
    this.remember(id);
    return false;
  }

  wasHandled(id: string): boolean {
    return this.handled.has(id) || this.terminal.has(id);
  }

  hasPendingFor(ref: CliSessionRef): boolean {
    for (const card of this.open.values()) if (card.ref === ref && this.owns(card.id)) return true;
    return false;
  }

  matches(ref: CliSessionRef, question: string): boolean {
    const normalized = question.replace(/\s+/g, "");
    for (const card of this.open.values()) {
      if (card.ref === ref && this.owns(card.id) && card.question.entries.some(entry => entry.title.replace(/\s+/g, "") === normalized)) return true;
    }
    return false;
  }

  refOf(id: string): CliSessionRef | undefined {
    return this.open.get(id)?.ref;
  }

  get openCount(): number {
    return this.open.size;
  }

  /** Reads the session file again (the session changed). Overlapping calls for one session collapse into one more read. */
  check(ref: CliSessionRef, file: string): Promise<boolean> {
    const running = this.reading.get(ref);
    if (running) {
      running.again = true;
      running.file = file;
      return running.done;
    }
    const state = { again: false, file, done: Promise.resolve(false) };
    this.reading.set(ref, state);
    state.done = this.drain(ref, state);
    return state.done;
  }

  private async drain(ref: CliSessionRef, state: { file: string; again: boolean }): Promise<boolean> {
    try {
      let current: boolean;
      do {
        state.again = false;
        current = await this.look(ref, state.file, state);
      } while (state.again && this.reading.get(ref) === state);
      return current && this.reading.get(ref) === state;
    } finally {
      if (this.reading.get(ref) === state) this.reading.delete(ref);
    }
  }

  private async look(ref: CliSessionRef, file: string, state: { file: string }): Promise<boolean> {
    const launch = this.options.workerLaunch?.(ref, file);
    if (launch === null) return false;
    let batch;
    try {
      batch = this.options.readTail
        ? { append: true, complete: true, changes: (await this.options.readTail(file)).map(questionChange), cursor: undefined }
        : await readChanges(file, this.now() - CODEX_QUESTION_MAX_AGE_MS, this.cursors.get(ref), launch?.offset);
    } catch (error) {
      this.options.log?.(`codex questions of ${ref}: ${String(error)}`);
      return false;
    }
    if (this.reading.get(ref) !== state || state.file !== file || (launch && !launch.current())) return false;
    // A truncated file or a partially flushed answer is not a replacement.
    if (!batch.complete || (!batch.append && !batch.changes.length && this.hasPendingFor(ref))) return false;
    if (batch.cursor) this.cursors.set(ref, batch.cursor);
    const previous = batch.append ? Array.from(this.open.values()).filter(card => card.ref === ref).map(card => card.question) : [];
    const { questions, retired } = applyChanges(previous, batch.changes);
    const now = this.now();
    // The discovery cutoff only governs new cards. Existing ones keep the
    // original TTL even when the call ages out of the cold scan window.
    const wanted = new Map<string, CodexAsyncQuestion>();
    for (const question of questions) {
      const id = codexQuestionId(ref, question.callId);
      if (this.open.has(id) || !question.ts || now - question.ts <= CODEX_QUESTION_MAX_AGE_MS) wanted.set(id, question);
    }
    for (const card of Array.from(this.open.values())) {
      if (card.ref !== ref || wanted.has(card.id)) continue;
      retired.delete(card.question.callId);
      this.close(card, "terminal");
      this.remember(card.id);
    }
    // A restart loses the announced bit. Only replay a closure when this
    // rollout actually contains the call followed by a reply or supersession.
    if (!batch.append) for (const callId of retired) {
      const id = codexQuestionId(ref, callId);
      if (this.wasHandled(id)) continue;
      this.remember(id);
      this.reportTerminal(id);
    }
    for (const [id, question] of wanted) {
      if (this.open.has(id) || this.wasHandled(id)) continue;
      const summary = clipUnits(question.entries.map((entry) => entry.title).join("\n"), SUMMARY_MAX);
      const message: Extract<DeviceCliMessage, { type: "cli.request" }> = {
        type: "cli.request",
        ref,
        id,
        ...(launch && batch.cursor && question.ts && question.ts >= launch.since ? { teamBindingId: launch.bindingId } : {}),
        kind: "question",
        tool: CODEX_ASYNC_QUESTION_TOOL,
        summary,
        questions: question.entries.map((entry) => entry.card),
        expiresAt: now + CARD_TTL_MS,
      };
      const card: OpenCard = { id, ref, question, message, knownToCore: !batch.append };
      this.open.set(id, card);
      if (this.options.linked() && this.options.emit(message)) card.knownToCore = true;
    }
    return true;
  }

  /** The session left the list. */
  drop(ref: CliSessionRef): void {
    this.reading.delete(ref);
    this.cursors.delete(ref);
    for (const card of Array.from(this.open.values())) if (card.ref === ref) this.close(card, "gone");
  }

  private recordUnsent(id: string, by: "terminal" | "gone" | "timeout"): void {
    if (this.unsent.has(id) || this.unsent.size < 200) this.unsent.set(id, by);
  }

  private reportTerminal(id: string): void {
    this.terminal.add(id);
    if (this.terminal.size > HANDLED_KEEP) this.terminal.delete(this.terminal.values().next().value!);
    if (this.options.linked()) this.options.emit({ type: "cli.request.resolved", id, by: "terminal" });
  }

  private close(card: OpenCard, by: "terminal" | "gone" | "timeout"): void {
    if (this.open.get(card.id) !== card) return;
    this.open.delete(card.id);
    if (by === "terminal" && card.knownToCore) {
      this.reportTerminal(card.id);
    } else if (card.knownToCore || by === "gone") {
      const sent = (this.options.linked() || by === "gone") && this.options.emit({ type: "cli.request.resolved", id: card.id, by });
      if (!sent) this.recordUnsent(card.id, by);
    }
  }

  private remember(id: string): void {
    this.handled.add(id);
    if (this.handled.size > HANDLED_KEEP) this.handled.delete(this.handled.values().next().value!);
  }

  /** What answering a card sends: the session and the reply text, or null when the card is dismissed (nothing is sent).
   * Only a definite pre-write refusal permits retry. Throws when the card is closed or the
   * answers do not cover every question. */
  reply(id: string, decision: "allow" | "deny", answers?: Readonly<Record<string, string>>): { ref: CliSessionRef; text: string } | null {
    const card = this.open.get(id);
    if (!card || !this.owns(id)) throw new CodexQuestionError("not_found", "request is closed");
    if (decision === "deny") {
      this.settle(id);
      return null;
    }
    const entries = card.question.entries;
    if (!answers || entries.some((entry) => !answers[entry.card.question]?.trim())) throw new CodexQuestionError("invalid");
    return { ref: card.ref, text: codexQuestionReply(card.question.callId, entries, answers) };
  }

  /** Close on dismissal, acceptance or ambiguous delivery. Core owns the durable receipt. */
  settle(id: string): void {
    this.open.delete(id);
    this.remember(id);
  }

  /** Core came back: flush buffered closures and announce the open cards again (Core keeps one card per id). */
  relink(refresh?: (ref: CliSessionRef) => Promise<boolean>): void {
    if (!this.options.linked()) return;
    for (const id of this.terminal) this.options.emit({ type: "cli.request.resolved", id, by: "terminal" });
    for (const [id, by] of Array.from(this.unsent.entries())) {
      if (this.options.emit({ type: "cli.request.resolved", id, by })) {
        this.unsent.delete(id);
      }
    }
    const checks = new Map<CliSessionRef, Promise<boolean>>();
    for (const card of Array.from(this.open.values())) {
      const announce = () => {
        if (this.open.get(card.id) === card && this.owns(card.id) && this.options.linked() && this.options.emit(card.message)) {
          card.knownToCore = true;
        }
      };
      if (!refresh) announce();
      else {
        const check = checks.get(card.ref) ?? refresh(card.ref);
        checks.set(card.ref, check);
        void check.then(current => { if (current) announce(); }).catch(error => this.options.log?.(String(error)));
      }
    }
  }

  /** Resolves all open Codex question cards as `gone` and returns closed request IDs (S2.35). */
  resolveAllAsGoneIds(): string[] {
    const ids: string[] = [];
    for (const card of Array.from(this.open.values())) {
      this.close(card, "gone");
      ids.push(card.id);
    }
    this.open.clear();
    this.reading.clear();
    return ids;
  }

  /** Resolves all open Codex question cards as `gone` and clears state (R06/F01). */
  resolveAllAsGone(): number {
    return this.resolveAllAsGoneIds().length;
  }

  clear(): void {
    this.open.clear();
    this.reading.clear();
    this.cursors.clear();
    this.unsent.clear();
    this.handled.clear();
    this.terminal.clear();
  }
}
