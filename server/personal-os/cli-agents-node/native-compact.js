import { statSync } from "node:fs";
import { open, stat } from "node:fs/promises";
import { isCliCommandRecord, isInterruptRecord } from "../../../shared/cli-agents.ts";
// Match native records, never a rendered notice, an echoed command, or the
// presence of a summary string in a model/tool response.
function object(value) {
    return !!value && typeof value === "object" && !Array.isArray(value);
}
export function isClaudeCompactRecord(record) {
    return object(record) && record.isSidechain !== true && ((record.type === "system" && record.subtype === "compact_boundary") ||
        (record.type === "user" && record.isCompactSummary === true));
}
function isCodexCompactItem(item) {
    return typeof item.type === "string" && /^context[_-]?compaction$/i.test(item.type);
}
export function isSuccessfulCodexCompactItem(item) {
    return isCodexCompactItem(item) && !item.error && (item.status == null || /^(completed|success|succeeded)$/i.test(String(item.status)));
}
export function isCodexCompactRecord(record) {
    if (!object(record) || (record.type !== "compacted" && record.type !== "event_msg"))
        return false;
    const payload = record.payload;
    if (!object(payload) || payload.error || payload.status === "failed")
        return false;
    if (record.type === "compacted")
        return true;
    if (payload.type === "context_compacted")
        return true;
    return payload.type === "item_completed" && object(payload.item) && isSuccessfulCodexCompactItem(payload.item);
}
const COMPACT_ERROR = /^(?:error:\s*)?(?:error (?:during compaction|running (?:remote )?compact task)|(?:context )?compaction failed|(?:not enough|no) messages to compact|conversation (?:is )?too short to compact|unknown (?:slash )?command:?\s*\/compact)\b/i;
/** Some TUI rejections never reach the transcript. Only a new, explicit
 * diagnostic counts as a rejection. Screen text is never a success receipt. */
export function compactScreenFailure(screen) {
    return screen.split(/\r?\n/).slice(-12).some(line => COMPACT_ERROR.test(line.replace(/^[\s⎿●■✖✗]+/u, "")));
}
const CLAUDE_DIVIDER_LINE = /^[─━═-]{3,}$/;
const CLAUDE_STATUS_LINE = /^(?:>>|⏵⏵|⏸|\?\s*for shortcuts\b|(?:bypass permissions|accept edits|plan mode|shift\+tab to cycle|context left|auto-compact)\b)/i;
const CLAUDE_PLACEHOLDER_TEXT = /^(?:Try\s+["“].+["”]|Ask\s+Claude\b.*|Type\s+a\s+message\b.*|Send a message to try again)$/i;
/** A nonempty line, including a wrapped continuation below the chevron,
 * might be the person's draft. Do not clear it or try a probe keystroke. */
export function claudeComposer(screen) {
    const lines = screen.trimEnd().split(/\r?\n/).map(line => line.trim()).filter(Boolean).slice(-10);
    if (!lines.length)
        return "unknown";
    if (/esc to (?:interrupt|cancel)|enter to (?:confirm|continue)/i.test(lines.join("\n")))
        return "unknown";
    // Exclude bottom mode/status lines such as `>> bypass permissions on (shift+tab to cycle)`.
    const box = lines.findLastIndex(line => /^❯(?:\s|$)/.test(line) || (/^>(?!>)(?:\s|$)/.test(line) && !CLAUDE_STATUS_LINE.test(line)));
    if (box < 0)
        return "unknown";
    const rest = lines[box].replace(/^[❯>]\s*/, "").trim();
    if (rest && !CLAUDE_PLACEHOLDER_TEXT.test(rest))
        return "draft";
    const next = lines[box + 1];
    return !next || CLAUDE_DIVIDER_LINE.test(next) || CLAUDE_STATUS_LINE.test(next) || /shift\+tab to cycle|\?\s*for shortcuts/i.test(next) ? "empty" : "unknown";
}
export function emptyClaudePrompt(screen) {
    return claudeComposer(screen) === "empty";
}
function outcome(row, engine, nativeId) {
    if (engine === "claude") {
        if (row.isSidechain || (row.sessionId && row.sessionId !== nativeId))
            return;
        if (isClaudeCompactRecord(row))
            return "complete";
        if (row.type === "assistant" && row.isApiErrorMessage === true)
            return "failed";
        const user = row.type === "user" && object(row.message) ? row.message.content : undefined;
        const text = row.type === "system" && row.subtype === "local_command" ? row.content : user;
        if (typeof text === "string") {
            if (isInterruptRecord(text) || /^\s*<local-command-stderr>/.test(text))
                return "failed";
            if (row.type === "user" && !row.isMeta && !isCliCommandRecord(text))
                return "unknown";
            if (COMPACT_ERROR.test(text.replace(/^<local-command-stdout>/, "").trim()))
                return "failed";
        }
    }
    else {
        const p = row.payload;
        if (!object(p) || (p.thread_id && p.thread_id !== nativeId))
            return;
        if (isCodexCompactRecord(row))
            return "complete";
        if (row.type !== "event_msg")
            return;
        if (p.type === "turn_aborted" || p.type === "error" ||
            (p.type === "item_completed" && object(p.item) && isCodexCompactItem(p.item)))
            return "failed";
        // Do not borrow a receipt from a later turn.
        if (p.type === "user_message" || p.type === "thread_rolled_back" || p.type === "task_complete" || p.type === "turn_complete")
            return "unknown";
    }
}
function record(line) {
    let row;
    try {
        row = JSON.parse(line);
    }
    catch {
        return;
    }
    if (!object(row))
        return;
    const ts = row.timestamp;
    const at = typeof ts === "number" ? (ts < 1e11 ? ts * 1000 : ts) : typeof ts === "string" ? Date.parse(ts) : NaN;
    return { row, at };
}
// Bound memory even if a rollout ends in a huge replacement_history or tool result.
const MAX_BYTES = 16 * 1024 * 1024;
async function read(handle, from, length) {
    if (length < 0 || length > MAX_BYTES)
        throw new Error("compact receipt outside read window");
    const data = Buffer.allocUnsafe(length);
    const { bytesRead } = await handle.read(data, 0, length, from);
    if (bytesRead !== length)
        throw new Error("compact transcript changed during read");
    return data;
}
/** Baseline immediately before the guarded write. If a queued request has
 * already been satisfied, do not issue another /compact. Fail closed if the
 * request falls outside the bounded history we can verify. */
export async function compactReceipt(file, engine, nativeId, requestedAt, signal) {
    const handle = await open(file, "r");
    try {
        const { dev, ino, size } = await handle.stat();
        for (let bytes = 256 * 1024;; bytes *= 2) {
            signal.throwIfAborted();
            const start = Math.max(0, size - bytes);
            const data = await read(handle, start, size - start);
            if (size && data.at(-1) !== 10)
                throw new Error("incomplete compact transcript");
            const lines = data.toString("utf8").split("\n");
            if (start)
                lines.shift();
            let reachedRequest = !start;
            for (const line of lines) {
                const parsed = record(line);
                if (!parsed)
                    continue;
                if (parsed.at < requestedAt)
                    reachedRequest = true;
                if (parsed.at >= requestedAt && outcome(parsed.row, engine, nativeId) === "complete")
                    return null;
            }
            if (reachedRequest)
                break;
        }
        let offset = size;
        const poll = async (beforeSend = false) => {
            signal.throwIfAborted();
            const current = await stat(file);
            if (current.dev !== dev || current.ino !== ino || current.size < offset)
                return "unknown";
            if (current.size === offset)
                return;
            const next = await open(file, "r");
            try {
                const identity = await next.stat();
                if (identity.dev !== dev || identity.ino !== ino)
                    return "unknown";
                const data = await read(next, offset, current.size - offset);
                const end = data.lastIndexOf(10);
                if (end < 0)
                    return beforeSend ? "unknown" : undefined;
                offset += end + 1;
                for (const line of data.toString("utf8", 0, end).split("\n")) {
                    const parsed = record(line);
                    if (!parsed || parsed.at < requestedAt)
                        continue;
                    const result = outcome(parsed.row, engine, nativeId);
                    if (result === "complete" || (result && !beforeSend))
                        return result;
                }
                // Any other activity since checking the empty composer invalidates
                // the write, including an incomplete record still being flushed.
                if (beforeSend)
                    return "unknown";
            }
            finally {
                await next.close();
            }
        };
        // The final recovery-key check must not yield between stat and write.
        return Object.assign(poll, {
            unchangedSinceSubmit() {
                if (signal.aborted || offset !== size)
                    return false;
                const current = statSync(file, { throwIfNoEntry: false });
                return !!current && current.dev === dev && current.ino === ino && current.size === size;
            },
        });
    }
    finally {
        await handle.close();
    }
}
