import { createHash } from "node:crypto";
import { CLI_LIMITS, CONVERSATION_TURNS, DETAIL_PAGE_SIZE, MAX_ITEMS_PER_MESSAGE, TURN_PREVIEW_MAX, isCliCommandRecord, isCliCompactNotice, isInterruptRecord, normalizeCliTaskItem, truncateUtf8, } from "../../shared/cli-agents.ts";
import { fileName, parseFileRef } from "../../shared/cli-files.ts";
import { collectTurnPlan } from "../../shared/cli-session-activity.ts";
const EDIT = /^(edit|write|multiedit|notebookedit|patch|apply_patch|replace|create)/i;
const READ = /^(read|view|cat|ls|list|glob|file_read)/i;
// The active turn is projected again on each append. Hash large completed tool
// outputs once, but account for an in-place completion of a running tool.
const outputs = new WeakMap();
function detailSignature(item) {
    if (item.kind !== "tool" || !item.output || item.output.length < 2048)
        return JSON.stringify(item);
    let known = outputs.get(item);
    if (known?.text !== item.output) {
        known = { text: item.output, digest: createHash("sha256").update(item.output).digest("hex") };
        outputs.set(item, known);
    }
    return JSON.stringify({ ...item, output: undefined, digest: known.digest });
}
function activityLabel(tool) {
    // Never put command arguments, stdout or private reasoning in a status update.
    if (EDIT.test(tool.name) || READ.test(tool.name)) {
        const edit = EDIT.test(tool.name);
        const path = parseFileRef(tool.input.split("\n", 1)[0].trim(), { loose: true })?.path;
        const name = path?.split(/[\\/]/).at(-1);
        return name ? `${edit ? "正在修改" : "正在读取"} ${truncateUtf8(name, 120)}` : edit ? "正在修改文件" : "正在读取文件";
    }
    if (/^(bash|shell|exec|terminal|command|run_command|device\.exec)/i.test(tool.name))
        return "正在执行命令";
    if (/^(grep|search|find|websearch|web_search|ripgrep)/i.test(tool.name))
        return "正在搜索";
    return "正在调用工具";
}
function projectTurn(raw, active, streamThinking = true) {
    const first = raw[0], last = raw[raw.length - 1];
    const turnId = first.id;
    const items = [], details = [];
    const pages = new Map();
    const touched = new Map();
    const interrupted = (last.kind === "turn" && last.phase === "aborted") || (last.kind === "user" && isInterruptRecord(last.text));
    const explicit = raw.some(item => item.kind === "assistant" && item.replyPhase === "final");
    const tail = raw.findLast(item => item.kind !== "turn" && !(item.kind === "notice" && item.level === "info") &&
        !(item.kind === "assistant" && item.replyPhase === "artifact"));
    const failed = tail?.kind === "notice" && tail.level === "error";
    const state = interrupted ? "aborted" : failed && !active ? "failed" : active ? "running" : "ended";
    let preview, provisionalId;
    let progress;
    const abortedAssistants = [];
    const revision = createHash("sha256");
    // Error notices followed by work in the same prompt segment have recovered and belong
    // in execution details only; consecutive unrecovered errors keep only the latest in chat.
    const visibleErrorIndices = new Set();
    {
        let recoveredInSegment = false;
        let keptUnrecovered = false;
        for (let index = raw.length - 1; index >= 0; index--) {
            const item = raw[index];
            if (item.kind === "user" && !isCliCommandRecord(item.text) && !isInterruptRecord(item.text)) {
                recoveredInSegment = false;
                keptUnrecovered = false;
            }
            else if (item.kind === "tool" || item.kind === "thinking" || (item.kind === "assistant" && item.text.trim().length > 0)) {
                recoveredInSegment = true;
            }
            else if (item.kind === "notice" && item.level === "error") {
                if (!recoveredInSegment && !keptUnrecovered) {
                    visibleErrorIndices.add(index);
                    keptUnrecovered = true;
                }
            }
        }
    }
    for (let index = 0; index < raw.length; index++) {
        const item = raw[index];
        if (item.kind === "turn" || (item.kind === "user" && isInterruptRecord(item.text)))
            continue;
        if (item.kind === "user" && !isCliCommandRecord(item.text) || item.kind === "notice" && isCliCompactNotice(item.text)) {
            // Steering is a boundary inside the same native turn. Preserve the last
            // visible reply here so reopening the session keeps it above the prompt.
            if (item.kind === "user" && (!item.queued || item.queuedByUser)) {
                if (progress) {
                    const { id, ts, seq, text, replyPhase } = progress;
                    items.push({ kind: "assistant", id, ts, seq, turnId, text: replyPhase ? truncateUtf8(text.trim(), TURN_PREVIEW_MAX) : text });
                }
                progress = undefined;
                abortedAssistants.length = 0;
                preview = undefined;
            }
            items.push({ ...item, turnId });
            continue;
        }
        if (item.kind === "notice" && item.level === "error") {
            if (visibleErrorIndices.has(index)) {
                items.push({ ...item, turnId });
            }
            else {
                details.push(item);
                revision.update(detailSignature(item));
            }
            continue;
        }
        // Thinking with words streams with the replies while the turn runs: some harnesses store their progress notes
        // as thinking, and the person saw nothing for minutes. Claude opts out so its reasoning stays in the process
        // log only; a finished turn always keeps thinking in the process log only.
        if (streamThinking && item.kind === "thinking" && active && !explicit && !interrupted && !failed && item.text.trim()) {
            items.push({ kind: "assistant", id: item.id, ts: item.ts, ...(item.seq !== undefined ? { seq: item.seq } : {}), turnId, text: item.text });
            details.push(item);
            revision.update(detailSignature(item));
            continue;
        }
        if (item.kind === "assistant") {
            if (item.replyPhase === "artifact" || item.replyPhase === "final") {
                progress = undefined;
                abortedAssistants.length = 0;
                items.push({ ...item, turnId });
                continue;
            }
            // While the turn is actively streaming, render every intermediate assistant
            // text block in the main conversation stream so earlier paragraphs stay visible;
            // once the turn completes cleanly, only the final conclusion stays in `items`.
            if (active && !explicit && !interrupted && !failed && item.text.trim()) {
                if (!item.replyPhase && item === tail)
                    provisionalId = item.id;
                items.push({ ...item, turnId, ...(item.replyPhase === "commentary" ? { replyPhase: undefined } : {}) });
                details.push(item);
                revision.update(detailSignature(item));
                continue;
            }
            // Unmarked engines can extend the same message. Keep its ID when it becomes final;
            // a subsequent operation moves the tentative text to the log instead.
            if (!explicit && !interrupted && !failed && !item.replyPhase && item === tail && item.text.trim()) {
                items.push({ ...item, turnId, replyPhase: "final" });
                continue;
            }
            if (item.text.trim()) {
                progress = item;
                if (interrupted)
                    abortedAssistants.push(item);
                if (active && !explicit)
                    preview = truncateUtf8(item.text.trim(), TURN_PREVIEW_MAX);
            }
        }
        if (item.kind === "tool" && item.status === "ok" && (EDIT.test(item.name) || READ.test(item.name))) {
            for (const line of item.input.split("\n")) {
                const path = parseFileRef(line.trim(), { loose: true })?.path;
                if (!path || path.length > CLI_LIMITS.cwd)
                    continue;
                if (/[\\/]/.test(path))
                    touched.set(fileName(path).toLowerCase(), path);
                if (!EDIT.test(item.name) || !/\.html?$/i.test(path))
                    continue;
                const key = path.toLowerCase();
                pages.delete(key);
                pages.set(key, path);
            }
        }
        if (item.kind === "user")
            continue;
        details.push(item);
        revision.update(detailSignature(item));
    }
    if (interrupted && abortedAssistants.length) {
        // Keep all streaming paragraphs that were visible right before interrupt instead of collapsing them.
        for (const assistant of abortedAssistants) {
            const { id, ts, seq, text } = assistant;
            items.push({ kind: "assistant", id, ts, seq, turnId, text });
        }
        abortedAssistants.length = 0;
        progress = undefined;
    }
    if (interrupted)
        items.push({ kind: "notice", id: last.id, ts: last.ts, seq: last.seq, turnId, level: "info", text: "已中断" });
    if (!items.length) {
        items.push({ kind: "turn", id: first.id, ts: first.ts, seq: first.seq, turnId, phase: active ? "started" : "ended" });
    }
    const tool = active && !explicit && !provisionalId ? details.findLast(item => item.kind === "tool" && item.status === "running") : undefined;
    // Discovery can still say idle when the first prompt and reasoning have arrived.
    // Keep that snapshot separate from the native start/end markers hidden by projection.
    const closed = last.kind === "turn" && last.phase !== "started";
    const marked = first.kind === "turn" && first.phase === "started";
    const plan = collectTurnPlan(raw, active);
    const info = {
        state, startedAt: first.ts, ...(active ? {} : { endedAt: last.ts }),
        ...(marked || closed ? { nativeComplete: closed } : {}),
        hasDetails: details.length > 0, revision: revision.digest("hex").slice(0, 24),
        ...(provisionalId ? { provisionalId } : preview ? { preview } : {}),
        ...(tool?.kind === "tool" ? { activity: activityLabel(tool) } : {}),
        ...(pages.size ? { pages: [...pages.values()].reverse().slice(0, 20) } : {}),
        ...(plan ? { plan } : {}),
    };
    if (touched.size) {
        const reply = items.flatMap(item => item.kind === "assistant" ? [item.text] : []).join("\n").toLowerCase();
        const files = [...touched].filter(([name]) => reply.includes(name)).slice(-20).map(([, path]) => path);
        if (files.length)
            info.files = files;
    }
    items[0] = { ...items[0], turnInfo: info };
    return { turnId, items, details };
}
/** Explicit harness boundaries take precedence over steering prompts. Older logs
 * lack boundaries, so a new ordinary user prompt closes their previous turn. */
export function projectConversation(items, active, options) {
    const streamThinking = options?.streamThinking ?? true;
    const turns = [];
    let pending = [], marked = false;
    const flush = (running) => {
        if (pending.length)
            turns.push(projectTurn(pending, running, streamThinking));
        pending = [];
        marked = false;
    };
    for (const input of items) {
        const item = normalizeCliTaskItem(input);
        if (item.kind === "turn") {
            if (item.phase === "started") {
                flush(false);
                marked = true;
                pending.push(item);
            }
            else {
                pending.push(item);
                flush(false);
            }
        }
        else if (item.kind === "user" && isInterruptRecord(item.text)) {
            pending.push(item);
            flush(false);
        }
        else {
            if (item.kind === "user" && isCliCommandRecord(item.text))
                continue;
            if (item.kind === "user" && !marked && !item.queued && !item.id.startsWith("guide:"))
                flush(false);
            pending.push(item);
        }
    }
    flush(active);
    return turns;
}
/** Reserve envelope space below the executor's 900k reply cap. An oversized
 * single turn stays intact for the stream's existing multi-frame transport. */
export function conversationPage(turns, options) {
    const detail = options.view === "detail";
    const cap = detail ? DETAIL_PAGE_SIZE : CONVERSATION_TURNS;
    const limit = Math.min(cap, Math.max(1, options.limit ?? cap));
    const log = detail ? turns.find(t => t.turnId === options.turnId)?.details ?? [] : [];
    const cursor = !options.before ? -1 : detail ? log.findIndex(i => i.id === options.before) : turns.findIndex(t => t.turnId === options.before);
    if (detail && options.before && cursor < 0)
        return { items: [], more: false };
    const end = cursor >= 0 ? cursor : detail ? log.length : turns.length;
    let start = end, bytes = 0, count = 0;
    while (start > 0 && end - start < limit) {
        const batch = detail ? [log[start - 1]] : turns[start - 1].items;
        const size = Buffer.byteLength(JSON.stringify(batch));
        if (count && (count + batch.length > MAX_ITEMS_PER_MESSAGE || bytes + size > 870_000))
            break;
        count += batch.length;
        bytes += size;
        start--;
    }
    return { items: detail ? log.slice(start, end) : turns.slice(start, end).flatMap(turn => turn.items), more: start > 0 };
}
