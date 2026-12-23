// Incremental transcript reader (plan 3.4). One reader per subscribed session
// file: it follows appended lines (fs.watch plus a 1 s stat fallback), keeps a
// partial last line for the next read, resets when the file is truncated or
// replaced, and serves backward paging from a lazily built line-start index.
import { realpathSync, watch } from "node:fs";
import { open, stat } from "node:fs/promises";
import path from "node:path";
import { MAX_ITEMS_PER_MESSAGE, PAGE_SIZE, isCliCompactNotice } from "../../../shared/cli-agents.ts";
import { harnessFor } from "./harness.ts";
import { imageLocator, itemHasImage, localImageLinks } from "./items.ts";
const DEFAULT_CHUNK = 1024 * 1024;
const LOOKAHEAD_LINES = 200;
const ID_CACHE_MAX = 20_000;
const LINE_SEQ_STRIDE = 64;
const TURN_MARK = Buffer.from("task_started");
function yieldLoop() {
    return new Promise((resolve) => setImmediate(resolve));
}
export class TranscriptReader {
    /** lines that were not valid JSON */
    parseErrors = 0;
    file;
    transcript;
    segment;
    chunk;
    opts;
    closed = false;
    started = false;
    generation = 0;
    alternateFormat = false;
    turnMarkers = false;
    /** Only explicit Codex turns can span several ordinary user prompts. */
    get hasTurnMarkers() { return this.turnMarkers; }
    // line-start index over complete lines
    starts = [];
    lineStart = 0;
    scanPos = 0;
    indexing = null;
    // tail state
    offset = 0;
    partial = Buffer.alloc(0);
    ino = 0;
    tools = new Map();
    tailCompact;
    ids = new Map();
    watcher = null;
    timer = null;
    polling = null;
    pollAgain = false;
    constructor(options) {
        this.opts = options;
        this.file = options.path;
        this.transcript = options.transcript ?? harnessFor(options.engine)?.transcript;
        this.segment = options.segment ?? path.basename(options.path).replace(/\.jsonl$/i, "");
        this.chunk = Math.max(64, options.chunkBytes ?? DEFAULT_CHUNK);
    }
    /** Monotonic generation of this file reader (>= 1); increments only on truncation/rotation/format reset. */
    get epoch() {
        return (this.opts.initialEpoch ?? 1) + this.generation;
    }
    /** Keep just the file identity and high-water mark while a subscription is closed, never the transcript. */
    get checkpoint() {
        return { ino: this.ino, bytes: this.offset, alternateFormat: this.alternateFormat };
    }
    /** Loads the newest page, then follows the file. */
    async start(previous) {
        if (this.started)
            throw new Error("reader already started");
        this.started = true;
        const page = await this.load(previous);
        if (this.closed)
            return page;
        if (this.opts.watch !== false) {
            try {
                const watchPath = typeof realpathSync.native === "function" ? realpathSync.native(this.file) : this.file;
                this.watcher = watch(watchPath, { persistent: false }, () => void this.poll());
                this.watcher.on("error", () => {
                    this.watcher?.close();
                    this.watcher = null;
                });
            }
            catch {
                this.watcher = null;
            }
        }
        this.timer = setInterval(() => void this.poll(), this.opts.pollMs ?? 1000);
        this.timer.unref();
        return page;
    }
    close() {
        this.closed = true;
        this.generation += 1;
        this.watcher?.close();
        this.watcher = null;
        if (this.timer)
            clearInterval(this.timer);
        this.timer = null;
        this.tools.clear();
        this.ids.clear();
    }
    /** Reads what was appended since the last read. Safe to call at any time;
     * calls are serialised. */
    poll() {
        if (this.closed || !this.started)
            return Promise.resolve();
        if (this.polling) {
            this.pollAgain = true;
            return this.polling;
        }
        this.polling = (async () => {
            try {
                do {
                    this.pollAgain = false;
                    await this.pollOnce();
                } while (this.pollAgain && !this.closed);
            }
            catch {
                // a transient read error is retried by the next tick
            }
            finally {
                this.polling = null;
            }
        })();
        return this.polling;
    }
    /** Items right before `before` (an item id), newest last. Without `before`,
     * the newest page. */
    async page(options = {}) {
        const limit = Math.min(MAX_ITEMS_PER_MESSAGE, Math.max(1, Math.trunc(options.limit ?? PAGE_SIZE)));
        const generation = this.generation;
        await this.ensureIndex();
        const mark = this.transcript?.alternateFormatMark;
        if (!this.started && mark)
            this.alternateFormat = await this.detectMarker(mark, 0, this.scanPos);
        if (generation !== this.generation)
            return { items: [], more: false };
        return this.buildPage(options.before, limit, new Map());
    }
    /** Device-local history walk. Unlike raw wire pages, blocks never overlap and need
     * no lookahead limit: keep unmatched results while walking back to their calls.
     * Each block is chronological; the consumer stops at a complete turn boundary. */
    async *history(before) {
        const generation = this.generation;
        await this.ensureIndex();
        if (this.closed || generation !== this.generation)
            return;
        const last = before === undefined ? this.starts.length - 1 : await this.findLine(before);
        if (last < 0)
            return;
        const results = new Map();
        for (let end = last + 1; end > 0;) {
            if (this.closed || generation !== this.generation)
                return;
            let start = end - 1;
            const right = this.starts[end] ?? this.lineStart;
            while (start > 0 && end - start < 256 && right - this.starts[start - 1] <= this.chunk)
                start--;
            const lines = await this.readLines(start, end);
            if (this.closed || generation !== this.generation || !lines.length)
                return;
            const tools = new Map();
            const ctx = this.ctxFor(tools, true);
            ctx.pendingResults = new Map();
            const mapped = this.mapLines(lines, ctx);
            for (const [callId, tool] of tools) {
                const result = results.get(callId);
                if (result) {
                    Object.assign(tool, result);
                    results.delete(callId);
                }
                else if (tool.status === "running" && this.started && before === undefined && !this.tools.has(callId)) {
                    // A late result may refer to a call older than the 40-item raw startup page.
                    this.tools.set(callId, { ...tool });
                }
            }
            for (const [id, result] of ctx.pendingResults)
                if (!results.has(id))
                    results.set(id, result);
            const items = [];
            const seen = new Set();
            let found = before === undefined || end !== last + 1;
            for (const { item, offset } of mapped) {
                if (!found && item.id === before) {
                    found = true;
                    break;
                }
                if (seen.has(item.id))
                    continue;
                seen.add(item.id);
                this.remember(item.id, offset);
                items.push(item);
            }
            if (!found)
                return;
            if (items.length || !start)
                yield { items, more: start > 0 };
            end = start;
            await yieldLoop();
        }
    }
    /** Re-open exactly the native record that advertised this image, including after a restart. */
    async imageSource(itemId, locator) {
        await this.ensureIndex();
        const offset = Number(locator.split(":")[1]);
        const line = this.lineAtOffset(offset);
        if (line < 0)
            return;
        const [entry] = await this.readLines(line, line + 1);
        if (!entry)
            return;
        const ctx = this.ctxFor(new Map(), false);
        // Cold page reads and live watches may have used different record formats.
        if (this.transcript?.alternateFormatMark)
            ctx.codexV2 = true;
        let source;
        ctx.imageRef = (at, candidate) => {
            const ref = imageLocator(at, candidate);
            if (ref === locator)
                source = candidate;
            return ref;
        };
        let mapped = this.mapLine(entry.text, offset, ctx);
        if (!mapped?.items.length && this.transcript?.retryImageWithoutAlternateFormat) {
            ctx.codexV2 = false;
            mapped = this.mapLine(entry.text, offset, ctx);
        }
        if (mapped?.items.some(item => itemHasImage(item, itemId, locator)))
            return source;
    }
    // -------------------------------------------------------------------------
    // loading and resetting
    async load(previous) {
        this.starts = [];
        this.lineStart = 0;
        this.scanPos = 0;
        this.indexing = null;
        this.partial = Buffer.alloc(0);
        this.tools = new Map();
        this.tailCompact = undefined;
        this.ids.clear();
        const generation = this.generation;
        let info;
        try {
            info = await stat(this.file);
        }
        catch {
            this.offset = 0;
            return { items: [], more: false };
        }
        this.ino = info.ino;
        // Index and classify the same bytes: a first v2 record can arrive while the initial page is loading.
        this.alternateFormat = false;
        this.turnMarkers = false;
        await this.ensureIndex(true);
        if (generation !== this.generation)
            return { items: [], more: false };
        if (previous && this.scanPos >= info.size && (this.lineStart < previous.bytes ||
            (previous.ino !== 0 && this.ino !== 0 && previous.ino !== this.ino) || previous.alternateFormat !== this.alternateFormat)) {
            this.generation += 1;
        }
        this.offset = this.lineStart;
        return this.buildPage(undefined, PAGE_SIZE, this.tools);
    }
    async detectMarker(mark, from, to) {
        let handle = null;
        try {
            handle = await open(this.file, "r");
            const buf = Buffer.alloc(this.chunk);
            let carry = Buffer.alloc(0);
            let pos = from;
            while (pos < to) {
                const { bytesRead } = await handle.read(buf, 0, Math.min(this.chunk, to - pos), pos);
                if (bytesRead === 0)
                    break;
                const data = Buffer.concat([carry, buf.subarray(0, bytesRead)]);
                if (data.includes(mark))
                    return true;
                carry = Buffer.from(data.subarray(Math.max(0, data.length - (mark.length - 1))));
                pos += bytesRead;
                await yieldLoop();
            }
            return false;
        }
        catch {
            return false;
        }
        finally {
            await handle?.close().catch(() => { });
        }
    }
    async reset() {
        this.generation += 1;
        const page = await this.load();
        if (!this.closed)
            this.opts.onReset?.(page, this.epoch);
    }
    // -------------------------------------------------------------------------
    // index
    ensureIndex(classify = !this.started) {
        if (this.indexing)
            return this.indexing;
        const generation = this.generation;
        const mark = classify ? this.transcript?.alternateFormatMark : undefined;
        const run = (async () => {
            let handle = null;
            try {
                handle = await open(this.file, "r");
                const buf = Buffer.alloc(this.chunk);
                let carry = Buffer.alloc(0);
                for (;;) {
                    if (generation !== this.generation)
                        return;
                    const { bytesRead } = await handle.read(buf, 0, buf.length, this.scanPos);
                    if (bytesRead === 0 || generation !== this.generation)
                        break;
                    const checkTurns = this.opts.engine === "codex" && !this.turnMarkers;
                    if ((mark && !this.alternateFormat) || checkTurns) {
                        const block = buf.subarray(0, bytesRead);
                        const data = carry.length ? Buffer.concat([carry, block]) : block;
                        if (mark && !this.alternateFormat)
                            this.alternateFormat = data.includes(mark);
                        if (checkTurns)
                            this.turnMarkers = data.includes(TURN_MARK);
                        carry = Buffer.from(data.subarray(1 - Math.max(mark?.length ?? 0, TURN_MARK.length)));
                    }
                    let from = 0;
                    for (;;) {
                        const nl = buf.indexOf(10, from);
                        if (nl < 0 || nl >= bytesRead)
                            break;
                        this.starts.push(this.lineStart);
                        this.lineStart = this.scanPos + nl + 1;
                        from = nl + 1;
                    }
                    this.scanPos += bytesRead;
                    await yieldLoop();
                }
            }
            catch {
                // an unreadable file simply has no index yet
            }
            finally {
                await handle?.close().catch(() => { });
            }
        })();
        const tracked = run.finally(() => {
            if (this.indexing === tracked)
                this.indexing = null;
        });
        this.indexing = tracked;
        return tracked;
    }
    lineAtOffset(offset) {
        let lo = 0;
        let hi = this.starts.length - 1;
        while (lo <= hi) {
            const mid = (lo + hi) >> 1;
            if (this.starts[mid] === offset)
                return mid;
            if (this.starts[mid] < offset)
                lo = mid + 1;
            else
                hi = mid - 1;
        }
        return -1;
    }
    async findLine(id) {
        const known = this.ids.get(id);
        if (known !== undefined) {
            const line = this.lineAtOffset(known);
            if (line >= 0)
                return line;
        }
        const own = new RegExp(`^${this.segment.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}:(\\d+)(?::\\d+)?$`).exec(id);
        if (own) {
            const line = this.lineAtOffset(Number(own[1]));
            if (line >= 0)
                return line;
        }
        // last resort: the first line that mentions the id (or its uuid prefix)
        const needles = [`"${id}"`];
        const prefix = id.split(":")[0];
        if (prefix && prefix !== id)
            needles.push(`"${prefix}"`);
        const total = this.starts.length;
        const step = 256;
        for (let from = 0; from < total; from += step) {
            const to = Math.min(total, from + step);
            const lines = await this.readLines(from, to);
            for (let i = 0; i < lines.length; i += 1) {
                const text = lines[i].text;
                if (this.transcript?.idPrefilter === false || needles.some((needle) => text.includes(needle))) {
                    const mapped = this.mapLine(text, lines[i].offset, this.ctxFor(new Map(), false));
                    if (mapped?.items.some(item => item.id === id))
                        return from + i;
                }
            }
            await yieldLoop();
        }
        return -1;
    }
    // -------------------------------------------------------------------------
    // paging
    async readLines(from, to) {
        if (from >= to || from >= this.starts.length)
            return [];
        const end = to >= this.starts.length ? this.lineStart : this.starts[to];
        const begin = this.starts[from];
        if (end <= begin)
            return [];
        let handle = null;
        try {
            handle = await open(this.file, "r");
            const buf = Buffer.alloc(end - begin);
            let read = 0;
            while (read < buf.length) {
                const { bytesRead } = await handle.read(buf, read, buf.length - read, begin + read);
                if (bytesRead === 0)
                    break;
                read += bytesRead;
            }
            const lines = [];
            let s = 0;
            while (s < read) {
                let e = buf.indexOf(10, s);
                if (e < 0 || e > read)
                    e = read;
                lines.push({ text: buf.toString("utf8", s, e), offset: begin + s });
                s = e + 1;
            }
            return lines;
        }
        catch {
            return [];
        }
        finally {
            await handle?.close().catch(() => { });
        }
    }
    ctxFor(tools, share) {
        return { imageRef: imageLocator, segment: this.segment, offset: 0, codexV2: this.alternateFormat, tools, shareTools: share };
    }
    /** Maps lines in order. Assigns deterministic byte-offset `seq` when the harness didn't supply a native `seq`. */
    mapLines(lines, ctx, onRow, live = false) {
        const out = [];
        for (const line of lines) {
            const mapped = this.mapLine(line.text, line.offset, ctx);
            if (!mapped)
                continue;
            if (mapped.row)
                onRow?.(mapped.row);
            for (let i = 0; i < mapped.items.length; i++) {
                const item = mapped.items[i];
                // Shared tool items already carry the seq from their initial tool_use line; preserve it on tool_result updates.
                if (item.seq === undefined) {
                    item.seq = line.offset * LINE_SEQ_STRIDE + Math.min(i, LINE_SEQ_STRIDE - 1) + 1;
                }
                // Assign seq on the registered call itself, but never mutate a previously
                // emitted live object when a result updates it later.
                out.push({ item: live && item.kind === "tool" ? { ...item } : item, offset: line.offset });
            }
        }
        return out;
    }
    mapLine(text, offset, ctx) {
        const trimmed = text.endsWith("\r") ? text.slice(0, -1) : text;
        if (trimmed.trim() === "")
            return null;
        if (!this.transcript)
            return null;
        let record;
        try {
            record = JSON.parse(trimmed);
        }
        catch {
            this.parseErrors += 1;
            return null;
        }
        ctx.offset = offset;
        const mapped = this.transcript.mapRecord(record, ctx);
        if (this.transcript.rewriteLocalImages)
            mapped.items = mapped.items.map(item => localImageLinks(item, ctx));
        if (!mapped.items.length || !this.transcript.dedupeCompactionNotices)
            return mapped;
        const notice = mapped.items[0];
        const row = record;
        const source = row.isCompactSummary ? "summary" : row.subtype ?? row.payload?.type ?? row.type;
        if (notice.kind !== "notice" || !isCliCompactNotice(notice.text) || !source || !["summary", "compact_boundary", "compacted", "context_compacted", "item_completed"].includes(source)) {
            ctx.compact = undefined;
            return mapped;
        }
        const last = ctx.compact;
        if (last && !last.sources.has(source) && Math.abs(notice.ts - last.ts) <= 30_000) {
            last.sources.add(source);
            return { ...mapped, items: [] };
        }
        ctx.compact = { ts: notice.ts, sources: new Set([source]) };
        return mapped;
    }
    remember(id, offset) {
        if (this.ids.size >= ID_CACHE_MAX) {
            const oldest = this.ids.keys().next().value;
            if (oldest !== undefined)
                this.ids.delete(oldest);
        }
        this.ids.set(id, offset);
    }
    async buildPage(before, limit, tools) {
        let endLine = this.starts.length;
        if (before !== undefined) {
            const line = await this.findLine(before);
            if (line < 0)
                return { items: [], more: false };
            endLine = line + 1;
        }
        let span = Math.max(50, limit * 2);
        let startLine = 0;
        let unique = [];
        for (;;) {
            startLine = Math.max(0, endLine - span);
            if (before !== undefined)
                tools = new Map();
            const ctx = this.ctxFor(tools, true);
            const lines = await this.readLines(startLine, endLine);
            let found = this.mapLines(lines, ctx);
            if (before === undefined && tools === this.tools)
                this.tailCompact = ctx.compact;
            if (before !== undefined) {
                // items of the cut line that come before `before`
                const cutIndex = found.findIndex((entry) => entry.item.id === before);
                if (cutIndex >= 0)
                    found = found.slice(0, cutIndex);
                else
                    found = found.filter((entry) => entry.offset < this.starts[endLine - 1]);
                // results that arrive after the page complete its running tools
                const ahead = await this.readLines(endLine, Math.min(this.starts.length, endLine + LOOKAHEAD_LINES));
                this.mapLines(ahead, ctx);
            }
            // a tool item appears twice when its result is in the window; keep the first slot.
            // The page is full only by distinct items: counting both slots ended a page early
            // and reported nothing older.
            const seen = new Set();
            unique = found.filter((entry) => {
                if (seen.has(entry.item.id))
                    return false;
                seen.add(entry.item.id);
                return true;
            });
            if (unique.length > limit || startLine === 0)
                break;
            span *= 2;
            await yieldLoop();
        }
        const slice = unique.slice(-limit);
        for (const entry of slice)
            this.remember(entry.item.id, entry.offset);
        return { items: slice.map((entry) => ({ ...entry.item })), more: unique.length > limit };
    }
    // -------------------------------------------------------------------------
    // tail
    async pollOnce() {
        let info;
        try {
            info = await stat(this.file);
        }
        catch {
            return; // missing for now; the next tick retries
        }
        if (info.size < this.offset + this.partial.length || (this.ino !== 0 && info.ino !== 0 && info.ino !== this.ino)) {
            await this.reset();
            return;
        }
        if (info.size === this.offset + this.partial.length)
            return;
        let handle = null;
        const generation = this.generation;
        try {
            handle = await open(this.file, "r");
            for (;;) {
                const from = this.offset + this.partial.length;
                const buf = Buffer.alloc(this.chunk);
                const { bytesRead } = await handle.read(buf, 0, buf.length, from);
                if (bytesRead === 0 || generation !== this.generation)
                    break;
                const data = Buffer.concat([this.partial, buf.subarray(0, bytesRead)]);
                const mark = this.transcript?.alternateFormatMark;
                if (mark && !this.alternateFormat && data.includes(mark, Math.max(0, this.partial.length - mark.length + 1))) {
                    await handle.close();
                    handle = null;
                    this.alternateFormat = true;
                    await this.reset();
                    return;
                }
                const base = this.offset;
                const last = data.lastIndexOf(10);
                if (last < 0) {
                    this.partial = data;
                    continue;
                }
                const complete = data.subarray(0, last + 1);
                this.partial = Buffer.from(data.subarray(last + 1));
                const lines = [];
                let s = 0;
                while (s < complete.length) {
                    const e = complete.indexOf(10, s);
                    lines.push({ text: complete.toString("utf8", s, e), offset: base + s });
                    s = e + 1;
                }
                this.offset = base + complete.length;
                const ctx = this.ctxFor(this.tools, true);
                ctx.compact = this.tailCompact;
                const mapped = this.mapLines(lines, ctx, this.opts.onRow, true);
                this.tailCompact = ctx.compact;
                for (const { item, offset } of mapped) {
                    if (item.kind === "turn" && item.phase === "started")
                        this.turnMarkers = true;
                    if (item.kind !== "tool" || !this.ids.has(item.id))
                        this.remember(item.id, offset);
                }
                for (let i = 0; i < mapped.length; i += MAX_ITEMS_PER_MESSAGE) {
                    this.opts.onItems?.(mapped.slice(i, i + MAX_ITEMS_PER_MESSAGE).map((entry) => entry.item), this.epoch);
                }
                if (bytesRead < buf.length)
                    break;
                await yieldLoop();
            }
        }
        finally {
            await handle?.close().catch(() => { });
        }
    }
}
