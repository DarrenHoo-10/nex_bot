import { createHash, randomUUID } from "node:crypto";
import { mkdir, open, readFile, readdir, rename, stat, unlink, writeFile, type FileHandle } from "node:fs/promises";
import path from "node:path";
import { isInterruptRecord, truncateUtf8, type CliEngine, type CliItem, type CliSessionRef } from "../../../shared/cli-agents.ts";
import { DAY_MS, TURN_BYTES, type TurnDigest } from "../../../shared/cli-timeline.ts";
import { extractReplyLead, requestText } from "../../../shared/cli-turn-text.ts";
import { redactSecretsInText } from "../../../shared/redact.ts";
import { harnessFor } from "./harness.ts";
import { claudeApiFailure, codexTurnIdFromItem, isCodexFailureNotice, type LedgerToolInputs } from "./items.ts";
import type { CodexAppDb } from "./codex-app-db.ts";

type RecordValue = Record<string, unknown>;
const object = (v: unknown): RecordValue => v && typeof v === "object" && !Array.isArray(v) ? v as RecordValue : {};
const string = (v: unknown) => typeof v === "string" ? v : "";
const clip = (v: unknown, count: number) => [...string(v)].slice(0, count).join("");
function parse(s: string): unknown { try { return JSON.parse(s); } catch { return null; } }
function timestamp(row: RecordValue) {
  const value = row.timestamp ?? row.created_at;
  return typeof value === "number" ? Math.trunc(value < 1e11 ? value * 1000 : value) : Date.parse(string(value));
}
interface PlanStep { key: string; text: string; status: string }
interface PendingCall { id: string; kind: "commit" | "push" | "create"; label: string }
export interface LedgerState {
  open: TurnDigest | null;
  lastTs: number;
  steps: PlanStep[];
  initialSteps?: PlanStep[];
  openPosition?: number;
  openTurnId?: string;
  closedTurnIds?: string[];
  lastClosedCodexFailure?: string;
  calls: PendingCall[];
  counts: [string, number][];
}
export const emptyLedger = (): LedgerState => ({ open: null, lastTs: 0, steps: [], calls: [], counts: [] });

export function boundedDigest(input: TurnDigest): TurnDigest {
  const d = structuredClone(input);
  d.plan.done = d.plan.done.slice(-64);
  d.events = d.events.slice(-32);
  while (Buffer.byteLength(JSON.stringify(d)) > TURN_BYTES) {
    if (d.events.length > 1) d.events.shift();
    else if (d.plan.done.length > 1) d.plan.done.pop();
    else if (d.reply.length > 48) d.reply = [...d.reply].slice(-Math.floor(d.reply.length / 3)).join("");
    else if (d.prompt.length > 32) d.prompt = clip(d.prompt, Math.floor(d.prompt.length / 3));
    else if (d.tools.length) d.tools.pop();
    else if (d.plan.doing) d.plan.doing = null;
    else if (d.plan.done.length) d.plan.done.pop();
    else if (d.replyLead) delete d.replyLead;
    else break;
  }
  return d;
}
const CLOSED_TURN_ID_LIMIT = 32;

function start(state: LedgerState, id: string, ts: number, position: number, nativeTurnId?: string) {
  state.openPosition = position;
  state.openTurnId = nativeTurnId;
  state.open = { turnId: truncateUtf8(id, 250), startedAt: ts, endedAt: null, outcome: "open", prompt: "", reply: "",
    plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [] };
  state.initialSteps = state.steps;
  state.lastTs = ts;
  state.calls = [];
  state.counts = [];
}
function finish(state: LedgerState, completed: TurnDigest[], ts: number, outcome: TurnDigest["outcome"], closedTurnId?: string) {
  if (!state.open) return;
  const closedId = closedTurnId ?? state.openTurnId ?? state.open.turnId;
  if (closedId) {
    const history = state.closedTurnIds ?? (state.closedTurnIds = []);
    if (!history.includes(closedId)) {
      history.push(closedId);
      if (history.length > CLOSED_TURN_ID_LIMIT) history.splice(0, history.length - CLOSED_TURN_ID_LIMIT);
    }
  }
  completed.push(boundedDigest({ ...state.open, outcome, endedAt: Math.max(state.open.startedAt, ts) }));
  state.open = null;
  state.openTurnId = undefined;
}

function isDigestReply(item: CliItem): item is Extract<CliItem, { kind: "assistant" }> {
  return item.kind === "assistant" && item.replyPhase !== "commentary" && item.replyPhase !== "artifact";
}

function consumeItems(state: LedgerState, items: CliItem[], engine: CliEngine, completed: TurnDigest[], offset?: number) {
  for (const item of items) {
    if (engine === "codex" && isCodexFailureNotice(item)) {
      const nativeTurnId = codexTurnIdFromItem(item, "ledger");
      const fallbackTurnId = item.id.replace(/:codex-turn-error$/, "");
      const turnId = nativeTurnId ?? fallbackTurnId;
      const failureKey = `${item.ts}:${item.text}`;
      // Replayed errors must not close a newer turn, even as a normal end.
      if (state.closedTurnIds?.includes(turnId) || (!nativeTurnId && state.lastClosedCodexFailure === failureKey)
          || (state.open && item.ts < state.open.startedAt)) continue;
      if (state.openTurnId && nativeTurnId && state.openTurnId !== nativeTurnId) {
        finish(state, completed, state.lastTs, "end");
      }
      if (!state.open) start(state, turnId, item.ts, offset ?? item.ts, nativeTurnId);
      state.open!.reply = item.text;
      finish(state, completed, item.ts, "error", nativeTurnId);
      if (!nativeTurnId) state.lastClosedCodexFailure = failureKey;
    } else if (item.kind === "turn") {
      if (item.phase === "started") {
        finish(state, completed, state.lastTs, "end");
        const nativeTurnId = codexTurnIdFromItem(item, "ledger");
        start(state, nativeTurnId ?? item.id.replace(/:started$/, ""), item.ts, offset ?? item.ts, nativeTurnId);
      } else {
        const nativeTurnId = codexTurnIdFromItem(item, "ledger");
        if (engine === "codex" && state.openTurnId && nativeTurnId && state.openTurnId !== nativeTurnId) continue;
        finish(state, completed, item.ts, item.phase === "aborted" ? "interrupted" : "end", nativeTurnId);
      }
    } else if (item.kind === "user" && !item.queued) {
      if (isInterruptRecord(item.text)) { finish(state, completed, item.ts, "interrupted"); continue; }
      if (engine !== "codex" || !state.open) {
        finish(state, completed, state.lastTs, "end");
        start(state, item.id, item.ts, offset ?? item.ts);
      }
      if (state.open && !state.open.prompt) state.open.prompt = clip(redactSecretsInText(requestText(item.text)), 200);
    } else if (state.open && isDigestReply(item)) {
      const lead = extractReplyLead(item.text);
      if (lead) state.open.replyLead = lead;
      else delete state.open.replyLead;
      state.open.reply = [...redactSecretsInText(item.text)].slice(-400).join("");
    }
    if (state.open) state.lastTs = Math.max(state.lastTs, item.ts);
  }
}
function updateSteps(state: LedgerState, next: PlanStep[]) {
  const turn = state.open;
  if (!turn) return;
  for (const step of next) {
    if (step.status === "completed" && state.steps.find(old => old.key === step.key)?.status !== "completed" && !turn.plan.done.includes(step.text))
      turn.plan.done.push(step.text);
  }
  turn.plan.done = turn.plan.done.slice(-128);
  state.steps = next;
  turn.plan.doing = next.find(s => s.status === "in_progress")?.text ?? null;
  turn.plan.total = next.length;
  turn.plan.completed = next.filter(s => s.status === "completed").length;
}
function call(state: LedgerState, id: string, name: string, args: RecordValue) {
  if (!state.open || !name) return;
  name = name.replace(/^functions\./, "").slice(0, 128);
  const count = state.counts.find(([n]) => n === name);
  if (count) count[1]++;
  else if (state.counts.length < 128) state.counts.push([name, 1]);
  state.open.tools = [...state.counts].sort((a,b) => b[1]-a[1]).slice(0,5);
  const plan = name === "TodoWrite" ? args.todos : name === "update_plan" ? args.plan : null;
  if (Array.isArray(plan)) {
    updateSteps(state, plan.slice(0,128).map(object).map(entry => {
      const text = clip(redactSecretsInText(string(entry.step ?? entry.content)), 200);
      return { key: text, text, status: string(entry.status) };
    }).filter(s => s.text));
  } else if (name === "TaskUpdate") {
    const key = string(args.taskId);
    const old = state.steps.find(s => s.key === key);
    const text = clip(redactSecretsInText(string(args.subject || old?.text)), 200);
    if (text) updateSteps(state, [...state.steps.filter(s => s.key !== key), { key, text, status: string(args.status || old?.status) }].slice(-128));
  } else if (name === "TaskCreate") {
    state.calls.push({ id, kind: "create", label: clip(redactSecretsInText(string(args.subject)), 200) });
  } else if (/^(bash|exec_command|shell_command|shell|run_command)$/i.test(name)) {
    const command = args.cmd ?? args.command ?? args.CommandLine;
    const cmd = Array.isArray(command) ? command.map(string).join(" ") : string(command);
    // A downstream process can mask git's exit code. Only attribute standalone git results.
    let piped = false;
    const withoutRedirects = cmd.replace(/"(?:\\.|[^"\\])*"|'[^']*'|\\.|(?:\d*(?:>>?|<)|&>>?)\s*(?:&\d+|"[^"]*"|'[^']*'|[^\s;&|]+)|\|/g, token => {
      if (token === "|") piped = true;
      return /^(?:\d*[<>]|&>)/.test(token) ? " " : token;
    });
    if (piped) return;
    const commands = /(?:^|&&|;|\n)\s*git\s+(?:(?:-C|-c)\s+(?:"[^"]+"|'[^']+'|\S+)\s+)*(commit|push)\b([^;&|\n]*)/g;
    for (const op of withoutRedirects.matchAll(commands)) {
      const branch = op[2].trim().split(/\s+/).filter(v => v && !v.startsWith("-")).slice(1).pop();
      state.calls.push({ id, kind: op[1] as "commit" | "push", label: branch ? "推送 " + clip(branch, 80) : "推送" });
    }
  }
  state.calls = state.calls.slice(-128);
}
function result(state: LedgerState, id: string, output: string, ok: boolean, ts: number) {
  const matches = state.calls.filter(c => c.id === id);
  state.calls = state.calls.filter(c => c.id !== id);
  if (!ok || !state.open) return;
  for (const pending of matches) recordSuccess(state,pending,output,ts);
}
function recordSuccess(state: LedgerState, pending: PendingCall, output: string, ts: number) {
  if (!state.open) return;
  if (pending.kind === "create") {
    const key = /(?:task\s*)?#(\d+)/i.exec(output)?.[1];
    if (key) updateSteps(state, [...state.steps, { key, text: pending.label, status: "pending" }].slice(-128));
    return;
  }
  const hash = /\[[^\]\n]+\s([0-9a-f]{5,40})\]/i.exec(output)?.[1];
  if (pending.kind === "commit" && !hash) return;
  state.open.events.push({ kind: pending.kind, ts, label: pending.kind === "commit" ? "提交 " + hash : pending.label });
  state.open.events = state.open.events.slice(-32);
}

export function consumeRecord(state: LedgerState, engine: CliEngine, input: unknown, offset: number): TurnDigest[] {
  const row = object(input), ts = timestamp(row);
  if (!Number.isFinite(ts) || row.isSidechain === true) return [];
  const completed: TurnDigest[] = [];
  const adapter = harnessFor(engine)?.transcript;
  const ctx = { segment: "ledger", offset, fallbackTs: ts, codexV2: row.type === "event_msg" };
  const items = adapter?.mapRecord(row, ctx).items ?? [];
  const payload = object(row.payload);
  if (engine === "codex" && state.open && row.type === "event_msg") {
    if (payload.type === "user_message" && !state.open.prompt) state.open.prompt = clip(redactSecretsInText(requestText(string(payload.message))), 200);
    const sameTurn = !state.openTurnId || !string(payload.turn_id) || string(payload.turn_id) === state.openTurnId;
    const final = payload.type === "task_complete" ? (sameTurn ? payload.last_agent_message : undefined)
      : payload.type === "agent_message" && payload.delivery !== "async" ? payload.message : undefined;
    if (typeof final === "string" && final && payload.phase !== "commentary") {
      const lead = extractReplyLead(final);
      if (lead) state.open.replyLead = lead;
      else delete state.open.replyLead;
      state.open.reply = Array.from(redactSecretsInText(final).slice(-800)).slice(-400).join("");
    }
  }
  consumeItems(state, items, engine, completed, offset);
  if (engine === "codex" && row.type === "response_item") {
    if (payload.type === "function_call") call(state, string(payload.call_id), string(payload.name), object(parse(string(payload.arguments))));
    if (payload.type === "function_call_output") {
      const out = string(payload.output);
      const data = object(out ? parse(out) : payload.output);
      const code = object(data.metadata).exit_code ?? data.exit_code;
      const ok = data.success !== false && (code !== undefined ? code === 0 : data.success === true || /^Process exited with code 0\b/im.test(out));
      result(state, string(payload.call_id), string(data.output ?? data.content) || out, ok, ts);
    }
  }
  if (payload.type === "item_completed") {
    const raw = object(payload.item);
    for (const item of items) if (item.kind === "tool") {
      call(state, item.id, item.name, object(raw.arguments ?? raw.input ?? raw.params ?? {command:raw.command}));
      result(state, item.id, string(raw.aggregated_output ?? raw.aggregatedOutput ?? raw.output), item.status === "ok", ts);
    }
  }
  if (engine === "agy" && Array.isArray(row.tool_calls)) {
    for (const [index,tool] of row.tool_calls.map(object).entries()) {
      const id = "agy:" + row.step_index + ":" + index;
      call(state,id,string(tool.name),object(tool.args));
      result(state,id,string(tool.output),row.status !== "ERROR" && row.status !== "RUNNING",ts);
    }
  }
  const message = object(row.message);
  if (state.open && items.some(isDigestReply)) {
    // Item previews may clip the front of a long reply; the digest keeps its actual ending.
    const raw = engine === "claude" ? message.content : engine === "agy" ? row.content
      : payload.type === "item_completed" ? object(payload.item).text : payload.content;
    const text = Array.isArray(raw) ? raw.map(object).map(block => string(block.text)).filter(Boolean).join("\n") : string(raw);
    if (text) state.open.reply = Array.from(redactSecretsInText(text).slice(-800)).slice(-400).join("");
  }
  if (Array.isArray(message.content)) for (const entry of message.content.map(object)) {
    if (entry.type === "tool_use") call(state, string(entry.id), string(entry.name), object(entry.input));
    if (entry.type === "tool_result") {
      const output = Array.isArray(entry.content) ? entry.content.map(v => string(object(v).text)).join("\n") : string(entry.content);
      result(state, string(entry.tool_use_id), output, entry.is_error !== true, ts);
    }
  }
  const failure = engine === "claude" && claudeApiFailure(row);
  if (failure) {
    // Some startup failures are the only record in the transcript.
    if (!state.open && !state.lastTs && row.type === "assistant") start(state, string(row.uuid) || "claude-error:" + offset, ts, offset);
    if (state.open) state.open.reply = failure;
    finish(state, completed, ts, "error");
  }
  if (state.open) state.lastTs = Math.max(state.lastTs, ts);
  return completed;
}

const BLOCK = 128 * 1024;
// Locate a complete old line while scanning backwards. Forward parsing still checks each timestamp.
async function recentOffset(file: FileHandle, end: number, cutoff: number) {
  const block = Buffer.alloc(BLOCK);
  for (let right = end; right > 0;) {
    const left = Math.max(0, right - BLOCK);
    const { bytesRead } = await file.read(block, 0, right-left, left);
    let stop = block.lastIndexOf(10, bytesRead-1);
    while (stop > 0) {
      const prev = block.lastIndexOf(10, stop-1);
      if (prev < 0 && left > 0) break;
      if (timestamp(object(parse(block.toString("utf8", prev+1,stop)))) < cutoff) return left + stop + 1;
      stop = prev;
    }
    right = left;
  }
  return 0;
}
// Files use byte offsets, database pages use item timestamps. Retain the plan baseline so
// replaying a turn does not report previously completed steps as newly completed.
type ReplayPoint = [position: number, endedAt: number, initialSteps?: PlanStep[]];
interface Checkpoint { identity: string; offset: number; state: LedgerState; recent?: ReplayPoint[] }
const REPLAY_MS = 6 * 3_600_000;
function rememberEnds(recent: ReplayPoint[], closed: TurnDigest[], position: number | undefined, steps: PlanStep[] | undefined, since: number) {
  if (position === undefined) return;
  for (const turn of closed) if (turn.endedAt !== null && turn.endedAt >= since) {
    recent.push(steps?.length ? [position, turn.endedAt, steps] : [position, turn.endedAt]);
  }
}
type Source = { ref: CliSessionRef; engine: CliEngine; activity: number; file?: string; app?: { db: Pick<CodexAppDb, "marker" | "page">; chat: { threadId: string } } };
type Send = (ref: CliSessionRef, turns: TurnDigest[]) => boolean;
export class TurnLedger {
  private queue = new Map<CliSessionRef, Source>();
  private seen = new Map<CliSessionRef, number>();
  private timer?: NodeJS.Timeout;
  private initialized = new Set<CliSessionRef>();
  private busy = false;
  private nextCleanup = 0;
  private closed = false;
  constructor(private dir: string, private send: Send, private debounceMs = 5000) {}
  offer(src: Source) {
    if (this.closed || src.activity < Date.now() - 7 * DAY_MS || this.seen.get(src.ref) === src.activity) return;
    this.seen.set(src.ref, src.activity);
    this.queue.set(src.ref, src);
    this.schedule();
  }
  close() {
    this.closed = true;
    clearTimeout(this.timer);
    this.queue.clear();
  }
  private schedule() {
    if (this.busy || this.closed || this.timer || !this.queue.size) return;
    this.timer = setTimeout(() => { this.timer = undefined; void this.drain(); }, this.debounceMs);
    this.timer.unref();
  }
  private async drain() {
    this.busy = true;
    try {
      while (!this.closed && this.queue.size) {
        const src = this.queue.values().next().value!;
        this.queue.delete(src.ref);
        try { await this.read(src); } catch { this.seen.delete(src.ref); }
      }
    } finally { this.busy = false; this.schedule(); }
  }
  private async read(src: Source) {
    await mkdir(this.dir, { recursive: true, mode: 0o700 });
    if (Date.now() >= this.nextCleanup) {
      this.nextCleanup = Date.now() + 3_600_000;
      for (const name of await readdir(this.dir)) {
        if (this.closed) return;
        if (!/^[0-9a-f]{64}\.json(?:\.[0-9a-f-]{36})?$/.test(name)) continue;
        const file = path.join(this.dir,name);
        try { if ((await stat(file)).mtimeMs < Date.now()-8*DAY_MS) await unlink(file); } catch { /* another connection already removed it */ }
      }
    }
    const checkpoint = path.join(this.dir, createHash("sha256").update(src.ref).digest("hex") + ".json");
    let saved: Checkpoint | undefined;
    try { saved = JSON.parse(await readFile(checkpoint, "utf8")); } catch { /* new session */ }
    const cutoff = Date.now() - 7 * DAY_MS;
    const first = !this.initialized.has(src.ref);
    const since = Date.now() - REPLAY_MS;
    if (!src.file) {
      if (src.app) await this.readApp(src.ref, src.engine, src.app, checkpoint, saved, cutoff, first, since);
      return;
    }
    const file = await open(src.file, "r");
    try {
      const stat = await file.stat();
      const identity = [src.file, stat.ino, stat.birthtimeMs].join(":");
      if (saved?.identity !== identity || saved.offset > stat.size) saved = undefined;
      const resumeAt = saved?.offset ?? 0;
      const recent = saved?.recent?.filter(([,end]) => end >= since);
      const rewind = first ? recent?.[0] : undefined;
      const legacy = first && saved && !recent;
      const cursor = saved && !legacy && !rewind ? { ...saved, recent: recent ?? [] } : {
        identity, offset: rewind?.[0] ?? await recentOffset(file, stat.size, cutoff),
        state: { ...emptyLedger(), steps: rewind?.[2] ?? [] }, recent: [] as ReplayPoint[],
      };
      if (this.closed) return;
      if (cursor.offset >= stat.size) {
        if (first && cursor.state.open && !this.send(src.ref,[boundedDigest(cursor.state.open)])) return;
        this.initialized.add(src.ref);
        return;
      }
      const block = Buffer.alloc(BLOCK);
      const maxLine = 16 * 1024 * 1024;
      let fragments: Buffer[] = [], pendingBytes = 0;
      let batch: TurnDigest[] = [];
      for (let position = cursor.offset; position < stat.size;) {
        if (this.closed) return;
        const { bytesRead } = await file.read(block, 0, Math.min(BLOCK, stat.size-position), position);
        if (!bytesRead) break;
        position += bytesRead;
        const buf = block.subarray(0,bytesRead);
        let start = 0;
        for (let end = buf.indexOf(10); end >= 0; end = buf.indexOf(10,start)) {
          const lineBytes = pendingBytes + end-start;
          if (lineBytes <= maxLine) {
            const tail = buf.subarray(start,end);
            const line = pendingBytes ? Buffer.concat([...fragments, tail],lineBytes) : tail;
            const record = parse(line.toString("utf8"));
            if (timestamp(object(record)) >= cutoff) {
              const openPosition = cursor.state.open ? cursor.state.openPosition : undefined;
              const initialSteps = cursor.state.open ? cursor.state.initialSteps : cursor.state.steps;
              const closed = consumeRecord(cursor.state,src.engine,record,cursor.offset);
              rememberEnds(cursor.recent,closed,openPosition ?? cursor.state.openPosition,initialSteps,since);
              batch.push(...closed.filter(t => cursor.offset >= resumeAt || (t.endedAt ?? 0) >= since));
            }
          }
          cursor.offset += lineBytes+1;
          fragments = [];
          pendingBytes = 0;
          start = end+1;
          if (batch.length >= 24) {
            if (!this.send(src.ref,batch)) return;
            await this.save(checkpoint,cursor);
            batch = [];
          }
        }
        pendingBytes += buf.length-start;
        if (pendingBytes > maxLine) fragments = [];
        else if (start < buf.length) fragments.push(Buffer.from(buf.subarray(start)));
      }
      if (cursor.state.open) batch.push(boundedDigest(cursor.state.open));
      if (!this.closed && (!batch.length || this.send(src.ref,batch))) {
        await this.save(checkpoint,cursor);
        this.initialized.add(src.ref);
      }
    } finally { await file.close(); }
  }
  private async readApp(ref: CliSessionRef, engine: CliEngine, app: NonNullable<Source["app"]>, checkpoint: string, saved: Checkpoint | undefined, cutoff: number, first: boolean, since: number) {
    const marker = await app.db.marker(app.chat.threadId);
    const retained = saved?.recent?.filter(([,end]) => end >= since);
    const rewind = first ? retained?.[0] : undefined;
    const legacy = first && saved && !retained;
    if (!marker || (saved?.identity === marker && !rewind && !legacy && !(first && saved.state.open))) return;
    const pages: (string | undefined)[] = [];
    let before: string | undefined;
    // Replay the last open turn as its items may have changed in place.
    const anchor = legacy ? cutoff : rewind?.[0] ?? saved?.state.open?.startedAt ?? saved?.offset ?? cutoff;
    const recent = retained?.filter(([position]) => position < anchor) ?? [];
    while (!this.closed) {
      const page = await app.db.page(app.chat.threadId, { before, limit: 128 });
      if (!page.items.length) break;
      pages.push(before);
      if (!page.more || page.items[0].ts < Math.max(cutoff,anchor) || page.items[0].id === before) break;
      before = page.items[0].id;
    }
    const state = emptyLedger();
    state.steps = rewind || legacy ? rewind?.[2] ?? [] : (saved?.state.open ? saved.state.initialSteps : saved?.state.steps) ?? [];
    let latest = anchor;
    for (const boundary of pages.reverse()) {
      if (this.closed) return;
      const rawTools: LedgerToolInputs = new Map();
      const page = await app.db.page(app.chat.threadId, { before: boundary, limit: 128, rawTools });
      const batch: TurnDigest[] = [];
      for (const item of page.items) {
        if (item.ts < Math.max(cutoff,anchor)) continue;
        const openPosition = state.open ? state.openPosition : undefined;
        const initialSteps = state.open ? state.initialSteps : state.steps;
        const closed: TurnDigest[] = [];
        consumeItems(state,[item],engine,closed);
        rememberEnds(recent,closed,openPosition ?? state.openPosition,initialSteps,since);
        batch.push(...closed.filter(t => !first || !saved || item.ts > saved.offset || (t.endedAt ?? 0) >= since));
        if (item.kind === "tool") {
          const raw = rawTools.get(item.id);
          const args = typeof raw?.input === "string" ? parse(raw.input) : raw?.input;
          call(state, item.id, item.name, object(args));
          result(state,item.id,string(raw?.output) || item.output || "",item.status === "ok",item.ts);
        }
        latest = Math.max(latest,item.ts);
        if (batch.length >= 24 && (this.closed || !this.send(ref,batch.splice(0)))) return;
      }
      if (batch.length && (this.closed || !this.send(ref,batch))) return;
      await new Promise<void>(resolve => setImmediate(resolve));
    }
    if (!this.closed && (!state.open || this.send(ref,[boundedDigest(state.open)]))) {
      await this.save(checkpoint,{ identity: marker, offset: latest, state, recent });
      this.initialized.add(ref);
    }
  }
  private async save(file: string, cursor: Checkpoint) {
    const staging = file + "." + randomUUID();
    await writeFile(staging, JSON.stringify(cursor), { mode: 0o600 });
    await rename(staging, file);
  }
}
