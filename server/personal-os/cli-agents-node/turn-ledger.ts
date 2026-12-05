import { createHash, randomUUID } from "node:crypto";
import { mkdir, open, readFile, rename, writeFile, type FileHandle } from "node:fs/promises";
import path from "node:path";
import { isInterruptRecord, truncateUtf8, type CliEngine, type CliItem, type CliSessionRef } from "../../../shared/cli-agents.ts";
import { DAY_MS, TURN_BYTES, type TurnDigest } from "../../../shared/cli-timeline.ts";
import { harnessFor } from "./harness.ts";
import type { CodexAppDb } from "./codex-app-db.ts";

type RecordValue = Record<string, unknown>;
const object = (v: unknown): RecordValue => v && typeof v === "object" && !Array.isArray(v) ? v as RecordValue : {};
const string = (v: unknown) => typeof v === "string" ? v : "";
const clip = (v: unknown, count: number) => [...string(v)].slice(0, count).join("");
function parse(s: string): unknown { try { return JSON.parse(s); } catch { return null; } }
function timestamp(row: RecordValue) {
  const value = row.timestamp ?? row.created_at;
  return typeof value === "number" ? value : Date.parse(string(value));
}
interface PlanStep { key: string; text: string; status: string }
interface PendingCall { id: string; kind: "commit" | "push" | "create"; label: string }
export interface LedgerState {
  open: TurnDigest | null;
  lastTs: number;
  steps: PlanStep[];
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
    else break;
  }
  return d;
}
function start(state: LedgerState, id: string, ts: number) {
  state.open = { turnId: truncateUtf8(id, 250), startedAt: ts, endedAt: null, outcome: "open", prompt: "", reply: "",
    plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [] };
  state.lastTs = ts;
  state.calls = [];
  state.counts = [];
}
function finish(state: LedgerState, completed: TurnDigest[], ts: number, outcome: TurnDigest["outcome"]) {
  if (!state.open) return;
  completed.push(boundedDigest({ ...state.open, outcome, endedAt: Math.max(state.open.startedAt, ts) }));
  state.open = null;
}

function consumeItems(state: LedgerState, items: CliItem[], engine: CliEngine, completed: TurnDigest[]) {
  for (const item of items) {
    if (item.kind === "turn") {
      if (item.phase === "started") {
        finish(state, completed, state.lastTs, "end");
        start(state, item.id.replace(/:started$/, ""), item.ts);
      } else finish(state, completed, item.ts, item.phase === "aborted" ? "interrupted" : "end");
    } else if (item.kind === "user" && !item.queued) {
      if (isInterruptRecord(item.text)) { finish(state, completed, item.ts, "interrupted"); continue; }
      if (engine !== "codex" || !state.open) {
        finish(state, completed, state.lastTs, "end");
        start(state, item.id, item.ts);
      }
      if (state.open && !state.open.prompt) state.open.prompt = clip(item.text, 200);
    } else if (item.kind === "assistant" && state.open && item.replyPhase !== "commentary") {
      state.open.reply = [...item.text].slice(-400).join("");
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
      const text = clip(entry.step ?? entry.content, 200);
      return { key: text, text, status: string(entry.status) };
    }).filter(s => s.text));
  } else if (name === "TaskUpdate") {
    const key = string(args.taskId);
    const old = state.steps.find(s => s.key === key);
    const text = clip(args.subject || old?.text, 200);
    if (text) updateSteps(state, [...state.steps.filter(s => s.key !== key), { key, text, status: string(args.status || old?.status) }].slice(-128));
  } else if (name === "TaskCreate") {
    state.calls.push({ id, kind: "create", label: clip(args.subject, 200) });
  } else if (/^(Bash|exec_command|shell_command|shell)$/.test(name)) {
    const cmd = string(args.cmd ?? args.command);
    const op = /(?:^|&&|;|\n)\s*git\s+(commit|push)\b([^;&|\n]*)/.exec(cmd);
    if (op) {
      const branch = op[2].trim().split(/\s+/).filter(v => v && !v.startsWith("-")).slice(1).pop();
      state.calls.push({ id, kind: op[1] as "commit" | "push", label: branch ? "推送 " + clip(branch, 80) : "推送" });
    }
  }
  state.calls = state.calls.slice(-128);
}
function result(state: LedgerState, id: string, output: string, ok: boolean, ts: number) {
  const pending = state.calls.find(c => c.id === id);
  if (!pending || !state.open) return;
  state.calls = state.calls.filter(c => c !== pending);
  if (!ok) return;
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
  consumeItems(state, adapter?.mapRecord(row, ctx).items ?? [], engine, completed);
  const payload = object(row.payload);
  if (engine === "codex" && row.type === "response_item") {
    if (payload.type === "function_call") call(state, string(payload.call_id), string(payload.name), object(parse(string(payload.arguments))));
    if (payload.type === "function_call_output") {
      const out = string(payload.output);
      result(state, string(payload.call_id), out, /(?:exited with code 0\b|"exit_code"\s*:\s*0\b)/i.test(out), ts);
    }
  }
  const message = object(row.message);
  if (Array.isArray(message.content)) for (const entry of message.content.map(object)) {
    if (entry.type === "tool_use") call(state, string(entry.id), string(entry.name), object(entry.input));
    if (entry.type === "tool_result") {
      const output = Array.isArray(entry.content) ? entry.content.map(v => string(object(v).text)).join("\n") : string(entry.content);
      result(state, string(entry.tool_use_id), output, entry.is_error !== true, ts);
    }
  }
  if (row.type === "system" && row.subtype === "api_error") finish(state, completed, ts, "error");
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
interface Checkpoint { identity: string; offset: number; state: LedgerState }
type Source = { ref: CliSessionRef; engine: CliEngine; activity: number; file?: string; app?: { db: Pick<CodexAppDb, "marker" | "page">; chat: { threadId: string } } };
type Send = (ref: CliSessionRef, turns: TurnDigest[]) => boolean;
export class TurnLedger {
  private queue = new Map<CliSessionRef, Source>();
  private seen = new Map<CliSessionRef, number>();
  private timer?: NodeJS.Timeout;
  private busy = false;
  private closed = false;
  constructor(private dir: string, private send: Send) {}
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
    this.timer = setTimeout(() => { this.timer = undefined; void this.drain(); }, 5000);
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
    const checkpoint = path.join(this.dir, createHash("sha256").update(src.ref).digest("hex") + ".json");
    let saved: Checkpoint | undefined;
    try { saved = JSON.parse(await readFile(checkpoint, "utf8")); } catch { /* new session */ }
    const cutoff = Date.now() - 7 * DAY_MS;
    if (!src.file) {
      if (src.app) await this.readApp(src.ref, src.engine, src.app, checkpoint, saved, cutoff);
      return;
    }
    const file = await open(src.file, "r");
    try {
      const stat = await file.stat();
      const identity = [src.file, stat.ino, stat.birthtimeMs].join(":");
      const cursor = saved?.identity === identity && saved.offset <= stat.size ? saved :
        { identity, offset: await recentOffset(file, stat.size, cutoff), state: emptyLedger() };
      if (cursor.offset >= stat.size || this.closed) return;
      const block = Buffer.alloc(BLOCK);
      let fragment = Buffer.alloc(0), skipped = 0;
      let batch: TurnDigest[] = [];
      for (let position = cursor.offset; position < stat.size;) {
        if (this.closed) return;
        const { bytesRead } = await file.read(block, 0, Math.min(BLOCK, stat.size-position), position);
        if (!bytesRead) break;
        position += bytesRead;
        const buf = Buffer.concat([fragment, block.subarray(0,bytesRead)]);
        let start = 0;
        for (let end = buf.indexOf(10); end >= 0; end = buf.indexOf(10,start)) {
          if (!skipped) {
            const record = parse(buf.toString("utf8",start,end));
            if (timestamp(object(record)) >= cutoff) batch.push(...consumeRecord(cursor.state, src.engine, record, cursor.offset));
          }
          cursor.offset += skipped + end-start+1;
          skipped = 0;
          start = end+1;
          if (batch.length >= 24) {
            if (!this.send(src.ref,batch)) return;
            await this.save(checkpoint,cursor);
            batch = [];
          }
        }
        fragment = buf.subarray(start);
        if (fragment.length > 16 * 1024 * 1024) { skipped += fragment.length; fragment = Buffer.alloc(0); }
      }
      if (cursor.state.open) batch.push(boundedDigest(cursor.state.open));
      if (!this.closed && (!batch.length || this.send(src.ref,batch))) await this.save(checkpoint,cursor);
    } finally { await file.close(); }
  }
  private async readApp(ref: CliSessionRef, engine: CliEngine, app: NonNullable<Source["app"]>, checkpoint: string, saved: Checkpoint | undefined, cutoff: number) {
    const marker = await app.db.marker(app.chat.threadId);
    if (!marker || saved?.identity === marker) return;
    const pages: CliItem[][] = [];
    let before: string | undefined;
    // Replay the last open turn as its items may have changed in place.
    const anchor = saved?.state.open?.startedAt ?? saved?.offset ?? cutoff;
    while (!this.closed) {
      const page = await app.db.page(app.chat.threadId, { before, limit: 128 });
      if (!page.items.length) break;
      pages.unshift(page.items);
      if (!page.more || page.items[0].ts < Math.max(cutoff,anchor) || page.items[0].id === before) break;
      before = page.items[0].id;
    }
    const state = emptyLedger();
    let latest = anchor;
    for (const page of pages) {
      const batch: TurnDigest[] = [];
      for (const item of page) {
        if (item.ts < Math.max(cutoff,anchor)) continue;
        consumeItems(state,[item],engine,batch);
        latest = Math.max(latest,item.ts);
        if (batch.length >= 24 && (this.closed || !this.send(ref,batch.splice(0)))) return;
      }
      if (batch.length && (this.closed || !this.send(ref,batch))) return;
    }
    if (!this.closed && (!state.open || this.send(ref,[boundedDigest(state.open)]))) await this.save(checkpoint,{ identity: marker, offset: latest, state });
  }
  private async save(file: string, cursor: Checkpoint) {
    const staging = file + "." + randomUUID();
    await writeFile(staging, JSON.stringify(cursor), { mode: 0o600 });
    await rename(staging, file);
  }
}
