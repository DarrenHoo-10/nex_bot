import { createHash, randomUUID } from "node:crypto";
import { mkdir, open, readFile, readdir, rename, stat, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { isInterruptRecord, truncateUtf8 } from "../../../shared/cli-agents.ts";
import { DAY_MS, TURN_BYTES } from "../../../shared/cli-timeline.ts";
import { requestText } from "../../../shared/cli-turn-text.ts";
import { redactSecretsInText } from "../../../shared/redact.ts";
import { harnessFor } from "./harness.ts";
import { isRetryingApiError } from "./items.ts";
const object = (v) => v && typeof v === "object" && !Array.isArray(v) ? v : {};
const string = (v) => typeof v === "string" ? v : "";
const clip = (v, count) => [...string(v)].slice(0, count).join("");
function parse(s) { try {
    return JSON.parse(s);
}
catch {
    return null;
} }
function timestamp(row) {
    const value = row.timestamp ?? row.created_at;
    return typeof value === "number" ? Math.trunc(value < 1e11 ? value * 1000 : value) : Date.parse(string(value));
}
export const emptyLedger = () => ({ open: null, lastTs: 0, steps: [], calls: [], counts: [] });
export function boundedDigest(input) {
    const d = structuredClone(input);
    d.plan.done = d.plan.done.slice(-64);
    d.events = d.events.slice(-32);
    while (Buffer.byteLength(JSON.stringify(d)) > TURN_BYTES) {
        if (d.events.length > 1)
            d.events.shift();
        else if (d.plan.done.length > 1)
            d.plan.done.pop();
        else if (d.reply.length > 48)
            d.reply = [...d.reply].slice(-Math.floor(d.reply.length / 3)).join("");
        else if (d.prompt.length > 32)
            d.prompt = clip(d.prompt, Math.floor(d.prompt.length / 3));
        else if (d.tools.length)
            d.tools.pop();
        else if (d.plan.doing)
            d.plan.doing = null;
        else if (d.plan.done.length)
            d.plan.done.pop();
        else
            break;
    }
    return d;
}
function start(state, id, ts, position) {
    state.openPosition = position;
    state.open = { turnId: truncateUtf8(id, 250), startedAt: ts, endedAt: null, outcome: "open", prompt: "", reply: "",
        plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [] };
    state.initialSteps = state.steps;
    state.lastTs = ts;
    state.calls = [];
    state.counts = [];
}
function finish(state, completed, ts, outcome) {
    if (!state.open)
        return;
    completed.push(boundedDigest({ ...state.open, outcome, endedAt: Math.max(state.open.startedAt, ts) }));
    state.open = null;
}
function consumeItems(state, items, engine, completed, offset) {
    for (const item of items) {
        if (item.kind === "turn") {
            if (item.phase === "started") {
                finish(state, completed, state.lastTs, "end");
                start(state, item.id.replace(/:started$/, ""), item.ts, offset ?? item.ts);
            }
            else
                finish(state, completed, item.ts, item.phase === "aborted" ? "interrupted" : "end");
        }
        else if (item.kind === "user" && !item.queued) {
            if (isInterruptRecord(item.text)) {
                finish(state, completed, item.ts, "interrupted");
                continue;
            }
            if (engine !== "codex" || !state.open) {
                finish(state, completed, state.lastTs, "end");
                start(state, item.id, item.ts, offset ?? item.ts);
            }
            if (state.open && !state.open.prompt)
                state.open.prompt = clip(redactSecretsInText(requestText(item.text)), 200);
        }
        else if (item.kind === "assistant" && state.open && item.replyPhase !== "commentary") {
            state.open.reply = [...redactSecretsInText(item.text)].slice(-400).join("");
        }
        if (state.open)
            state.lastTs = Math.max(state.lastTs, item.ts);
    }
}
function updateSteps(state, next) {
    const turn = state.open;
    if (!turn)
        return;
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
function call(state, id, name, args) {
    if (!state.open || !name)
        return;
    name = name.replace(/^functions\./, "").slice(0, 128);
    const count = state.counts.find(([n]) => n === name);
    if (count)
        count[1]++;
    else if (state.counts.length < 128)
        state.counts.push([name, 1]);
    state.open.tools = [...state.counts].sort((a, b) => b[1] - a[1]).slice(0, 5);
    const plan = name === "TodoWrite" ? args.todos : name === "update_plan" ? args.plan : null;
    if (Array.isArray(plan)) {
        updateSteps(state, plan.slice(0, 128).map(object).map(entry => {
            const text = clip(redactSecretsInText(string(entry.step ?? entry.content)), 200);
            return { key: text, text, status: string(entry.status) };
        }).filter(s => s.text));
    }
    else if (name === "TaskUpdate") {
        const key = string(args.taskId);
        const old = state.steps.find(s => s.key === key);
        const text = clip(redactSecretsInText(string(args.subject || old?.text)), 200);
        if (text)
            updateSteps(state, [...state.steps.filter(s => s.key !== key), { key, text, status: string(args.status || old?.status) }].slice(-128));
    }
    else if (name === "TaskCreate") {
        state.calls.push({ id, kind: "create", label: clip(redactSecretsInText(string(args.subject)), 200) });
    }
    else if (/^(bash|exec_command|shell_command|shell|run_command)$/i.test(name)) {
        const command = args.cmd ?? args.command ?? args.CommandLine;
        const cmd = Array.isArray(command) ? command.map(string).join(" ") : string(command);
        // A downstream process can mask git's exit code. Only attribute standalone git results.
        let piped = false;
        const withoutRedirects = cmd.replace(/"(?:\\.|[^"\\])*"|'[^']*'|\\.|(?:\d*(?:>>?|<)|&>>?)\s*(?:&\d+|"[^"]*"|'[^']*'|[^\s;&|]+)|\|/g, token => {
            if (token === "|")
                piped = true;
            return /^(?:\d*[<>]|&>)/.test(token) ? " " : token;
        });
        if (piped)
            return;
        const commands = /(?:^|&&|;|\n)\s*git\s+(?:(?:-C|-c)\s+(?:"[^"]+"|'[^']+'|\S+)\s+)*(commit|push)\b([^;&|\n]*)/g;
        for (const op of withoutRedirects.matchAll(commands)) {
            const branch = op[2].trim().split(/\s+/).filter(v => v && !v.startsWith("-")).slice(1).pop();
            state.calls.push({ id, kind: op[1], label: branch ? "推送 " + clip(branch, 80) : "推送" });
        }
    }
    state.calls = state.calls.slice(-128);
}
function result(state, id, output, ok, ts) {
    const matches = state.calls.filter(c => c.id === id);
    state.calls = state.calls.filter(c => c.id !== id);
    if (!ok || !state.open)
        return;
    for (const pending of matches)
        recordSuccess(state, pending, output, ts);
}
function recordSuccess(state, pending, output, ts) {
    if (!state.open)
        return;
    if (pending.kind === "create") {
        const key = /(?:task\s*)?#(\d+)/i.exec(output)?.[1];
        if (key)
            updateSteps(state, [...state.steps, { key, text: pending.label, status: "pending" }].slice(-128));
        return;
    }
    const hash = /\[[^\]\n]+\s([0-9a-f]{5,40})\]/i.exec(output)?.[1];
    if (pending.kind === "commit" && !hash)
        return;
    state.open.events.push({ kind: pending.kind, ts, label: pending.kind === "commit" ? "提交 " + hash : pending.label });
    state.open.events = state.open.events.slice(-32);
}
export function consumeRecord(state, engine, input, offset) {
    const row = object(input), ts = timestamp(row);
    if (!Number.isFinite(ts) || row.isSidechain === true)
        return [];
    const completed = [];
    const adapter = harnessFor(engine)?.transcript;
    const ctx = { segment: "ledger", offset, fallbackTs: ts, codexV2: row.type === "event_msg" };
    const items = adapter?.mapRecord(row, ctx).items ?? [];
    const payload = object(row.payload);
    if (engine === "codex" && state.open && row.type === "event_msg") {
        if (payload.type === "user_message" && !state.open.prompt)
            state.open.prompt = clip(redactSecretsInText(requestText(string(payload.message))), 200);
        const final = payload.type === "task_complete" ? payload.last_agent_message : payload.type === "agent_message" ? payload.message : undefined;
        if (typeof final === "string" && final && payload.phase !== "commentary")
            state.open.reply = Array.from(redactSecretsInText(final).slice(-800)).slice(-400).join("");
    }
    consumeItems(state, items, engine, completed, offset);
    if (engine === "codex" && row.type === "response_item") {
        if (payload.type === "function_call")
            call(state, string(payload.call_id), string(payload.name), object(parse(string(payload.arguments))));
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
        for (const item of items)
            if (item.kind === "tool") {
                call(state, item.id, item.name, object(raw.arguments ?? raw.input ?? raw.params ?? { command: raw.command }));
                result(state, item.id, string(raw.aggregated_output ?? raw.aggregatedOutput ?? raw.output), item.status === "ok", ts);
            }
    }
    if (engine === "agy" && Array.isArray(row.tool_calls)) {
        for (const [index, tool] of row.tool_calls.map(object).entries()) {
            const id = "agy:" + row.step_index + ":" + index;
            call(state, id, string(tool.name), object(tool.args));
            result(state, id, string(tool.output), row.status !== "ERROR" && row.status !== "RUNNING", ts);
        }
    }
    const message = object(row.message);
    if (state.open && items.some(item => item.kind === "assistant" && item.replyPhase !== "commentary")) {
        // Item previews may clip the front of a long reply; the digest keeps its actual ending.
        const raw = engine === "claude" ? message.content : engine === "agy" ? row.content
            : payload.type === "item_completed" ? object(payload.item).text : payload.content;
        const text = Array.isArray(raw) ? raw.map(object).map(block => string(block.text)).filter(Boolean).join("\n") : string(raw);
        if (text)
            state.open.reply = Array.from(redactSecretsInText(text).slice(-800)).slice(-400).join("");
    }
    if (Array.isArray(message.content))
        for (const entry of message.content.map(object)) {
            if (entry.type === "tool_use")
                call(state, string(entry.id), string(entry.name), object(entry.input));
            if (entry.type === "tool_result") {
                const output = Array.isArray(entry.content) ? entry.content.map(v => string(object(v).text)).join("\n") : string(entry.content);
                result(state, string(entry.tool_use_id), output, entry.is_error !== true, ts);
            }
        }
    if (row.type === "system" && row.subtype === "api_error" && !isRetryingApiError(row))
        finish(state, completed, ts, "error");
    if (state.open)
        state.lastTs = Math.max(state.lastTs, ts);
    return completed;
}
const BLOCK = 128 * 1024;
// Locate a complete old line while scanning backwards. Forward parsing still checks each timestamp.
async function recentOffset(file, end, cutoff) {
    const block = Buffer.alloc(BLOCK);
    for (let right = end; right > 0;) {
        const left = Math.max(0, right - BLOCK);
        const { bytesRead } = await file.read(block, 0, right - left, left);
        let stop = block.lastIndexOf(10, bytesRead - 1);
        while (stop > 0) {
            const prev = block.lastIndexOf(10, stop - 1);
            if (prev < 0 && left > 0)
                break;
            if (timestamp(object(parse(block.toString("utf8", prev + 1, stop)))) < cutoff)
                return left + stop + 1;
            stop = prev;
        }
        right = left;
    }
    return 0;
}
const REPLAY_MS = 6 * 3_600_000;
function rememberEnds(recent, closed, position, steps, since) {
    if (position === undefined)
        return;
    for (const turn of closed)
        if (turn.endedAt !== null && turn.endedAt >= since) {
            recent.push(steps?.length ? [position, turn.endedAt, steps] : [position, turn.endedAt]);
        }
}
export class TurnLedger {
    dir;
    send;
    debounceMs;
    queue = new Map();
    seen = new Map();
    timer;
    initialized = new Set();
    busy = false;
    nextCleanup = 0;
    closed = false;
    constructor(dir, send, debounceMs = 5000) {
        this.dir = dir;
        this.send = send;
        this.debounceMs = debounceMs;
    }
    offer(src) {
        if (this.closed || src.activity < Date.now() - 7 * DAY_MS || this.seen.get(src.ref) === src.activity)
            return;
        this.seen.set(src.ref, src.activity);
        this.queue.set(src.ref, src);
        this.schedule();
    }
    close() {
        this.closed = true;
        clearTimeout(this.timer);
        this.queue.clear();
    }
    schedule() {
        if (this.busy || this.closed || this.timer || !this.queue.size)
            return;
        this.timer = setTimeout(() => { this.timer = undefined; void this.drain(); }, this.debounceMs);
        this.timer.unref();
    }
    async drain() {
        this.busy = true;
        try {
            while (!this.closed && this.queue.size) {
                const src = this.queue.values().next().value;
                this.queue.delete(src.ref);
                try {
                    await this.read(src);
                }
                catch {
                    this.seen.delete(src.ref);
                }
            }
        }
        finally {
            this.busy = false;
            this.schedule();
        }
    }
    async read(src) {
        await mkdir(this.dir, { recursive: true, mode: 0o700 });
        if (Date.now() >= this.nextCleanup) {
            this.nextCleanup = Date.now() + 3_600_000;
            for (const name of await readdir(this.dir)) {
                if (this.closed)
                    return;
                if (!/^[0-9a-f]{64}\.json(?:\.[0-9a-f-]{36})?$/.test(name))
                    continue;
                const file = path.join(this.dir, name);
                try {
                    if ((await stat(file)).mtimeMs < Date.now() - 8 * DAY_MS)
                        await unlink(file);
                }
                catch { /* another connection already removed it */ }
            }
        }
        const checkpoint = path.join(this.dir, createHash("sha256").update(src.ref).digest("hex") + ".json");
        let saved;
        try {
            saved = JSON.parse(await readFile(checkpoint, "utf8"));
        }
        catch { /* new session */ }
        const cutoff = Date.now() - 7 * DAY_MS;
        const first = !this.initialized.has(src.ref);
        const since = Date.now() - REPLAY_MS;
        if (!src.file) {
            if (src.app)
                await this.readApp(src.ref, src.engine, src.app, checkpoint, saved, cutoff, first, since);
            return;
        }
        const file = await open(src.file, "r");
        try {
            const stat = await file.stat();
            const identity = [src.file, stat.ino, stat.birthtimeMs].join(":");
            if (saved?.identity !== identity || saved.offset > stat.size)
                saved = undefined;
            const resumeAt = saved?.offset ?? 0;
            const recent = saved?.recent?.filter(([, end]) => end >= since);
            const rewind = first ? recent?.[0] : undefined;
            const legacy = first && saved && !recent;
            const cursor = saved && !legacy && !rewind ? { ...saved, recent: recent ?? [] } : {
                identity, offset: rewind?.[0] ?? await recentOffset(file, stat.size, cutoff),
                state: { ...emptyLedger(), steps: rewind?.[2] ?? [] }, recent: [],
            };
            if (this.closed)
                return;
            if (cursor.offset >= stat.size) {
                if (first && cursor.state.open && !this.send(src.ref, [boundedDigest(cursor.state.open)]))
                    return;
                this.initialized.add(src.ref);
                return;
            }
            const block = Buffer.alloc(BLOCK);
            const maxLine = 16 * 1024 * 1024;
            let fragments = [], pendingBytes = 0;
            let batch = [];
            for (let position = cursor.offset; position < stat.size;) {
                if (this.closed)
                    return;
                const { bytesRead } = await file.read(block, 0, Math.min(BLOCK, stat.size - position), position);
                if (!bytesRead)
                    break;
                position += bytesRead;
                const buf = block.subarray(0, bytesRead);
                let start = 0;
                for (let end = buf.indexOf(10); end >= 0; end = buf.indexOf(10, start)) {
                    const lineBytes = pendingBytes + end - start;
                    if (lineBytes <= maxLine) {
                        const tail = buf.subarray(start, end);
                        const line = pendingBytes ? Buffer.concat([...fragments, tail], lineBytes) : tail;
                        const record = parse(line.toString("utf8"));
                        if (timestamp(object(record)) >= cutoff) {
                            const { openPosition, initialSteps } = cursor.state;
                            const closed = consumeRecord(cursor.state, src.engine, record, cursor.offset);
                            rememberEnds(cursor.recent, closed, openPosition, initialSteps, since);
                            batch.push(...closed.filter(t => cursor.offset >= resumeAt || (t.endedAt ?? 0) >= since));
                        }
                    }
                    cursor.offset += lineBytes + 1;
                    fragments = [];
                    pendingBytes = 0;
                    start = end + 1;
                    if (batch.length >= 24) {
                        if (!this.send(src.ref, batch))
                            return;
                        await this.save(checkpoint, cursor);
                        batch = [];
                    }
                }
                pendingBytes += buf.length - start;
                if (pendingBytes > maxLine)
                    fragments = [];
                else if (start < buf.length)
                    fragments.push(Buffer.from(buf.subarray(start)));
            }
            if (cursor.state.open)
                batch.push(boundedDigest(cursor.state.open));
            if (!this.closed && (!batch.length || this.send(src.ref, batch))) {
                await this.save(checkpoint, cursor);
                this.initialized.add(src.ref);
            }
        }
        finally {
            await file.close();
        }
    }
    async readApp(ref, engine, app, checkpoint, saved, cutoff, first, since) {
        const marker = await app.db.marker(app.chat.threadId);
        const retained = saved?.recent?.filter(([, end]) => end >= since);
        const rewind = first ? retained?.[0] : undefined;
        const legacy = first && saved && !retained;
        if (!marker || (saved?.identity === marker && !rewind && !legacy && !(first && saved.state.open)))
            return;
        const pages = [];
        let before;
        // Replay the last open turn as its items may have changed in place.
        const anchor = legacy ? cutoff : rewind?.[0] ?? saved?.state.open?.startedAt ?? saved?.offset ?? cutoff;
        const recent = retained?.filter(([position]) => position < anchor) ?? [];
        while (!this.closed) {
            const page = await app.db.page(app.chat.threadId, { before, limit: 128 });
            if (!page.items.length)
                break;
            pages.push(before);
            if (!page.more || page.items[0].ts < Math.max(cutoff, anchor) || page.items[0].id === before)
                break;
            before = page.items[0].id;
        }
        const state = emptyLedger();
        state.steps = rewind || legacy ? rewind?.[2] ?? [] : (saved?.state.open ? saved.state.initialSteps : saved?.state.steps) ?? [];
        let latest = anchor;
        for (const boundary of pages.reverse()) {
            if (this.closed)
                return;
            const rawTools = new Map();
            const page = await app.db.page(app.chat.threadId, { before: boundary, limit: 128, rawTools });
            const batch = [];
            for (const item of page.items) {
                if (item.ts < Math.max(cutoff, anchor))
                    continue;
                const { openPosition, initialSteps } = state;
                const closed = [];
                consumeItems(state, [item], engine, closed);
                rememberEnds(recent, closed, openPosition, initialSteps, since);
                batch.push(...closed.filter(t => !first || !saved || item.ts > saved.offset || (t.endedAt ?? 0) >= since));
                if (item.kind === "tool") {
                    const raw = rawTools.get(item.id);
                    const args = typeof raw?.input === "string" ? parse(raw.input) : raw?.input;
                    call(state, item.id, item.name, object(args));
                    result(state, item.id, string(raw?.output) || item.output || "", item.status === "ok", item.ts);
                }
                latest = Math.max(latest, item.ts);
                if (batch.length >= 24 && (this.closed || !this.send(ref, batch.splice(0))))
                    return;
            }
            if (batch.length && (this.closed || !this.send(ref, batch)))
                return;
            await new Promise(resolve => setImmediate(resolve));
        }
        if (!this.closed && (!state.open || this.send(ref, [boundedDigest(state.open)]))) {
            await this.save(checkpoint, { identity: marker, offset: latest, state, recent });
            this.initialized.add(ref);
        }
    }
    async save(file, cursor) {
        const staging = file + "." + randomUUID();
        await writeFile(staging, JSON.stringify(cursor), { mode: 0o600 });
        await rename(staging, file);
    }
}
