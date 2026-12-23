// Pure mappers from Claude Code / Codex transcript records to CliItem
// (plan 3.4). Nothing here touches the disk. Unknown record types are
// ignored, every text field is cut with truncateUtf8, and a tool result
// completes the matching running tool item through ctx.tools.
import { CLI_COMPACT_TEXT, CLI_LIMITS, ITEM_TEXT_MAX, SUMMARY_MAX, TOOL_OUTPUT_MAX, cliAgentMessageItem, cliTaskEnd, cliTaskNotice, formatCliAgentSender, isCliCommandRecord, modelFailureReason, parseCliAgentMessage, parseCliTaskNotification, truncateUtf8, unwrapPastedContent, } from "../../../shared/cli-agents.ts";
import { fileURLToPath } from "node:url";
import { createHash } from "node:crypto";
import { isVideoFileName, stripLocalCliMediaHints, videoExtension } from "../../../shared/cli-images.ts";
import { publicFailureText } from "../../../shared/public-errors.ts";
import { formatCompactTokens } from "../../../shared/token-count.ts";
import { claudeCompactUsage } from "./context-usage.ts";
import { isCodexCompactRecord, isSuccessfulCodexCompactItem } from "./native-compact.ts";
import { unwrapInboxWords } from "./inbox.ts";
import { revisedUserText } from "./regeneration.ts";
import { ASK_USER_QUESTION_TOOL, parseAskQuestions } from "../../../shared/ask-question.ts";
import { toolEdits } from "../../../shared/cli-tool-edits.ts";
import { CODEX_ASYNC_QUESTION_TOOL, parseCodexAsyncQuestions, parseCodexQuestionReply } from "./codex-questions.ts";
/** Cuts to `max` UTF-16 units without splitting a surrogate pair (the wire
 * parsers cap strings in units). */
export function clipUnits(text, max) {
    if (text.length <= max)
        return text;
    let end = max;
    const code = text.charCodeAt(end - 1);
    if (code >= 0xd800 && code <= 0xdbff)
        end -= 1;
    return text.slice(0, end);
}
export function imageLocator(offset, source) {
    return `history:${offset}:${createHash("sha256").update(source.kind).update("\0").update(source.value).digest("hex")}`;
}
/** Rewrite local Markdown image/video destinations only. Keep literal examples inside code intact. */
export function localImageLinks(item, ctx) {
    const imageRef = ctx.imageRef;
    if (!imageRef || (item.kind !== "assistant" && item.kind !== "user") || !item.text.includes("]("))
        return item;
    let count = 0;
    const text = item.text.replace(/`{3}[\s\S]*?`{3}|`[^`\n]*`|(!?\[([^\]\n]*)\]\()\s*(?:<([^<>\n]+)>|([^\]\n]*?\.(?:png|jpe?g|webp|mp4|m4v|webm|mov)))\s*\)/gi, (match, before, label, quoted, bare) => {
        if (!before || count >= 20)
            return match;
        let value = (quoted ?? bare ?? "").trim();
        if (/^file:\/\//i.test(value)) {
            try {
                value = fileURLToPath(value);
            }
            catch {
                return match;
            }
        }
        else {
            if (/^(?:[a-z][a-z+.-]{1,}:|[\\/]{2}|\/api\/)/i.test(value))
                return match;
            try {
                value = decodeURIComponent(value).replace(/^\/([a-z]:[\\/])/i, "$1");
            }
            catch { /* a literal percent in a filename */ }
        }
        const videoExt = videoExtension(value);
        const isImg = /\.(?:png|jpe?g|webp)$/i.test(value);
        if (!isImg && !videoExt)
            return match;
        if (isImg && !before.startsWith("!"))
            return match;
        count++;
        const locator = imageRef(ctx.offset, { kind: "markdown", value });
        if (videoExt) {
            const cleanLabel = (label ?? "").trim();
            const fallbackName = value.split(/[\\/]/).pop() || `视频.${videoExt}`;
            const finalLabel = cleanLabel
                ? (isVideoFileName(cleanLabel) ? cleanLabel : `${cleanLabel}.${videoExt}`)
                : fallbackName;
            return `![${finalLabel.replace(/[[\]\\\r\n]/g, "_")}](${locator})`;
        }
        return before + locator + ")";
    });
    return text === item.text ? item : { ...item, text };
}
export function itemHasImage(item, itemId, locator) {
    return item.id === itemId && (item.kind === "user" || item.kind === "assistant") &&
        ((item.kind === "user" && !!item.images?.includes(locator)) || item.text.includes("(" + locator + ")"));
}
export const COMPACT_TEXT = CLI_COMPACT_TEXT;
/** Stop pressed in NexBot, as the session's record shows it. */
export const REMOTE_STOP_TEXT = "你在 NexBot 上按了停止";
const TOOL_INDEX_MAX = 2000;
/** a text block made only of `<system-reminder>` sections */
const SYSTEM_REMINDER_BLOCK = /^\s*(?:<system-reminder>(?:(?!<\/system-reminder>)[\s\S])*<\/system-reminder>\s*)+$/;
const ID_MAX = 200;
function isRec(value) {
    return typeof value === "object" && value !== null && !Array.isArray(value);
}
function asStr(value) {
    return typeof value === "string" ? value : undefined;
}
function nonEmpty(value) {
    return typeof value === "string" && value.length > 0 ? value : undefined;
}
function parseTs(value, fallback) {
    if (typeof value === "string") {
        const ms = Date.parse(value);
        if (Number.isFinite(ms) && ms >= 0)
            return Math.trunc(ms);
    }
    else if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
        return Math.trunc(value < 1e11 ? value * 1000 : value);
    }
    return fallback ?? 0;
}
function clipId(id) {
    return id.length > ID_MAX ? id.slice(0, ID_MAX) : id;
}
function fallbackId(ctx, suffix) {
    const base = `${ctx.segment}:${ctx.offset}`;
    return clipId(suffix === undefined ? base : `${base}:${suffix}`);
}
function cleanUserText(text) {
    return stripLocalCliMediaHints(revisedUserText(text));
}
function itemText(text) {
    return truncateUtf8(text, ITEM_TEXT_MAX);
}
function summary(text) {
    return truncateUtf8(text, SUMMARY_MAX);
}
function output(text) {
    return truncateUtf8(text, TOOL_OUTPUT_MAX);
}
function notice(id, ts, level, text) {
    return { kind: "notice", id: clipId(id), ts, level, text: truncateUtf8(text, 4096) };
}
function registerTool(ctx, callId, item) {
    if (!callId)
        return;
    const tools = (ctx.tools ??= new Map());
    tools.delete(callId);
    tools.set(callId, item);
    if (tools.size > TOOL_INDEX_MAX) {
        const oldest = tools.keys().next().value;
        if (oldest !== undefined)
            tools.delete(oldest);
    }
}
/** Completes a registered tool item in place. Returns it (a copy unless
 * ctx.shareTools), or null when unknown. */
function completeTool(ctx, callId, status, text) {
    if (!callId)
        return null;
    const tool = ctx.tools?.get(callId);
    if (!tool) {
        ctx.pendingResults?.set(callId, { status, ...(text ? { output: output(text) } : {}) });
        return null;
    }
    tool.status = status;
    if (text !== undefined && text !== "")
        tool.output = output(text);
    return ctx.shareTools ? tool : { ...tool };
}
const SUMMARY_KEYS = [
    "command",
    "commandline",
    "cmd",
    "file_path",
    "filepath",
    "targetfile",
    "path",
    "pattern",
    "url",
    "query",
    "searchpath",
    "directorypath",
    "task_name",
    "taskname",
    "description",
    "prompt",
];
/** One short line for a tool call's arguments, at most SUMMARY_MAX bytes.
 * Matches canonical snake_case, camelCase and PascalCase keys across harnesses;
 * future harnesses may pass extra priority keys without changing this helper. */
export function summarizeInput(input, extraKeys) {
    if (typeof input === "string")
        return summary(input);
    if (!isRec(input))
        return input === undefined || input === null ? "" : summary(String(input));
    if (input.run_in_background === true) {
        const command = typeof input.command === "string" ? truncateUtf8(input.command, 200) : undefined;
        const title = input.description ?? input.prompt;
        const description = typeof title === "string" ? truncateUtf8(title, 200) : undefined;
        if (command || description)
            return summary(JSON.stringify({ run_in_background: true, command, description }));
    }
    if (typeof input.subject === "string" && typeof input.description === "string") {
        return summary(JSON.stringify({ subject: truncateUtf8(input.subject, 200), taskId: input.taskId, status: input.status }));
    }
    const byLower = new Map();
    for (const [key, value] of Object.entries(input)) {
        const normalized = key.toLowerCase();
        if (!byLower.has(normalized))
            byLower.set(normalized, value);
    }
    // a sub-agent call names its task (Claude's Agent `description`, Codex's spawn_agent `task_name`);
    // `prompt` and `message` are the whole brief
    const keys = extraKeys?.length ? [...extraKeys.map((key) => key.toLowerCase()), ...SUMMARY_KEYS] : SUMMARY_KEYS;
    for (const key of keys) {
        const value = byLower.get(key);
        if (typeof value === "string" && value)
            return summary(value);
        if ((key === "command" || key === "cmd") && Array.isArray(value) && value.every((part) => typeof part === "string")) {
            return summary(value.join(" "));
        }
    }
    try {
        return summary(JSON.stringify(input) ?? "");
    }
    catch {
        return "";
    }
}
/** Wire-safe CliItem builders shared by every harness adapter so limits and
 * argument summarization stay identical across Claude, Codex, AGY, ZCode and
 * future harnesses. */
export function buildUserItem(input) {
    const images = input.images?.filter(Boolean).slice(0, CLI_LIMITS.images).map((entry) => clipUnits(entry, CLI_LIMITS.imagePath));
    return {
        kind: "user",
        id: clipId(input.id),
        ts: input.ts,
        text: itemText(revisedUserText(input.text)),
        ...(images?.length ? { images } : {}),
        ...(input.queued ? { queued: true } : {}),
        ...(input.queuedByUser ? { queuedByUser: true } : {}),
    };
}
export function buildAssistantItem(input) {
    return {
        kind: "assistant",
        id: clipId(input.id),
        ts: input.ts,
        text: itemText(input.text),
        ...(input.replyPhase ? { replyPhase: input.replyPhase } : {}),
    };
}
export function buildThinkingItem(input) {
    return { kind: "thinking", id: clipId(input.id), ts: input.ts, text: summary(input.text) };
}
export function buildToolItem(input) {
    const renderedOutput = input.output === undefined ? "" : output(jsonText(input.output));
    const edits = input.input === undefined ? undefined : toolEdits(input.name, input.input);
    return {
        kind: "tool",
        id: clipId(input.id),
        ts: input.ts,
        name: clipUnits(input.name, CLI_LIMITS.toolName),
        input: input.input === undefined ? "" : summarizeInput(input.input, input.inputKeys),
        status: input.status,
        ...(renderedOutput ? { output: renderedOutput } : {}),
        ...(edits ? { edits } : {}),
    };
}
export function buildNoticeItem(input) {
    return {
        kind: "notice",
        id: clipId(input.id),
        ts: input.ts,
        level: input.level,
        text: truncateUtf8(input.text, CLI_LIMITS.noticeText),
        ...(input.taskEnd ? { taskEnd: input.taskEnd } : {}),
    };
}
/** Appends a streaming chunk to an assistant or thinking item under the wire cap. */
export function appendItemText(item, delta) {
    item.text = item.kind === "thinking" ? summary(item.text + delta) : itemText(item.text + delta);
}
/** Applies a streaming tool update under the same caps as transcript readers. */
export function updateToolItem(item, patch) {
    if (patch.name)
        item.name = clipUnits(patch.name, CLI_LIMITS.toolName);
    if (patch.status)
        item.status = patch.status;
    if (patch.rawInput !== undefined)
        item.input = summarizeInput(patch.rawInput, patch.inputKeys);
    if (patch.rawOutput !== undefined)
        item.output = output(jsonText(patch.rawOutput));
}
function jsonText(value) {
    if (typeof value === "string")
        return value;
    try {
        return JSON.stringify(value) ?? "";
    }
    catch {
        return "";
    }
}
/** Text of a message.content-like value: a string, or text-ish blocks. */
function blocksText(content, imagePlaceholder = false, skipReminders = false) {
    if (typeof content === "string")
        return content;
    if (!Array.isArray(content))
        return "";
    const parts = [];
    for (const block of content) {
        if (typeof block === "string") {
            if (!skipReminders || !SYSTEM_REMINDER_BLOCK.test(block))
                parts.push(block);
        }
        else if (isRec(block)) {
            const text = asStr(block.text);
            if (text !== undefined && (block.type === undefined || /text/i.test(String(block.type)))) {
                if (!skipReminders || !SYSTEM_REMINDER_BLOCK.test(text))
                    parts.push(text);
            }
            else if (imagePlaceholder && typeof block.type === "string" && /image/i.test(block.type)) {
                parts.push("[image]");
            }
        }
    }
    return parts.join("\n");
}
const IMAGE_SOURCE_RE = /\[Image(?: #\d+)?: source: ([^\]\n]+)\]/g;
/** Pulls `[Image: source: <path>]` markers out of text. */
function extractImagePaths(text) {
    const images = [];
    const cleaned = text.replace(IMAGE_SOURCE_RE, (_m, p) => {
        images.push(p.trim());
        return "";
    });
    return { text: images.length > 0 ? cleaned.trim() : text, images };
}
// ---------------------------------------------------------------------------
// Claude
function remoteInboxItem(remote, baseId, ts) {
    return "stop" in remote
        ? notice(baseId, ts, "info", REMOTE_STOP_TEXT)
        : { kind: "user", id: baseId, ts, text: itemText(cleanUserText(remote.text)) };
}
function claudePeerItem(origin, fallbackText, baseId, ts) {
    if (origin.kind !== "peer")
        return null;
    const body = typeof origin.body === "string" ? origin.body : undefined;
    const remote = (body ? unwrapInboxWords(body) : null) ?? unwrapInboxWords(fallbackText);
    if (remote)
        return remoteInboxItem(remote, baseId, ts);
    const parsed = parseCliAgentMessage(fallbackText);
    const cleanBody = (body ?? parsed?.body ?? "").trim();
    if (!cleanBody)
        return null;
    const rawFrom = nonEmpty(origin.from) ?? nonEmpty(origin.senderTaskId);
    const rawName = nonEmpty(origin.name);
    const isAgent = parsed?.source === "agent" ||
        nonEmpty(origin.senderTaskId) !== undefined ||
        (rawFrom !== undefined && !rawFrom.startsWith("uds:") && !rawFrom.startsWith("local_"));
    const source = isAgent ? "agent" : "session";
    const sender = formatCliAgentSender(source, rawFrom, rawName) ?? parsed?.sender ?? (isAgent ? "子 Agent" : "其他会话");
    return cliAgentMessageItem(baseId, ts, { source, sender, body: cleanBody });
}
export function claudeRecordToItems(record, ctx) {
    const none = { items: [] };
    if (!isRec(record))
        return none;
    const type = asStr(record.type);
    if (!type)
        return none;
    switch (type) {
        case "custom-title": {
            const customTitle = nonEmpty(record.customTitle);
            return customTitle ? { items: [], row: { customTitle } } : none;
        }
        case "agent-name": {
            const agentName = nonEmpty(record.agentName);
            return agentName ? { items: [], row: { agentName } } : none;
        }
        case "mode": {
            const mode = nonEmpty(record.mode);
            return mode ? { items: [], row: { mode } } : none;
        }
        case "pr-link": {
            const prUrl = nonEmpty(record.prUrl) ?? nonEmpty(record.url);
            return prUrl ? { items: [], row: { prUrl } } : none;
        }
        case "user":
        case "assistant":
        case "system":
        case "attachment":
            break;
        default:
            return none; // queue-operation, last-prompt, file-history-*, api-request*, cost-state, ...
    }
    if (record.isSidechain === true)
        return none; // sub-agent records
    const ts = parseTs(record.timestamp, ctx.fallbackTs);
    const uuid = nonEmpty(record.uuid);
    const baseId = clipId(uuid ?? fallbackId(ctx));
    const message = isRec(record.message) ? record.message : undefined;
    if (type === "user") {
        if (record.isCompactSummary === true)
            return { items: [notice(baseId, ts, "info", COMPACT_TEXT)] };
        const origin = isRec(record.origin) ? record.origin : undefined;
        if (origin?.kind === "task-notification") {
            const task = parseCliTaskNotification(blocksText(message?.content));
            return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
        }
        if (origin?.kind === "peer") {
            const peer = claudePeerItem(origin, blocksText(message?.content, false, true), baseId, ts);
            return peer ? { items: [peer] } : none;
        }
        if (record.isMeta === true) {
            const remote = unwrapInboxWords(blocksText(message?.content, false, true));
            if (remote)
                return { items: [remoteInboxItem(remote, baseId, ts)] };
            const task = parseCliTaskNotification(blocksText(message?.content));
            return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
        }
        return { items: claudeUser(record, message, ctx, baseId, ts) };
    }
    if (type === "assistant")
        return claudeAssistant(record, message, ctx, uuid, ts);
    if (type === "attachment") {
        const attachment = isRec(record.attachment) ? record.attachment : undefined;
        if (attachment?.type === "task_notification") {
            const task = cliTaskEnd(attachment.taskId, attachment.status);
            return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
        }
        if (!attachment || attachment.type !== "queued_command")
            return none;
        const raw = attachment.prompt ?? attachment.content ?? attachment.text;
        const text = unwrapPastedContent(blocksText(raw, false, true));
        const origin = isRec(attachment.origin) ? attachment.origin : undefined;
        if (attachment.commandMode === "task-notification" || origin?.kind === "task-notification") {
            const task = parseCliTaskNotification(text);
            return task ? { items: [cliTaskNotice(baseId, ts, task)] } : none;
        }
        if (origin?.kind === "peer") {
            const peer = claudePeerItem(origin, text, baseId, ts);
            return peer ? { items: [peer] } : none;
        }
        const remote = unwrapInboxWords(text);
        if (remote)
            return { items: [remoteInboxItem(remote, baseId, ts)] };
        const peer = parseCliAgentMessage(text);
        if (peer)
            return { items: [cliAgentMessageItem(baseId, ts, peer)] };
        if (attachment.isMeta === true)
            return none;
        const cleaned = cleanUserText(text);
        if (!cleaned.trim())
            return none;
        return { items: [{ kind: "user", id: baseId, ts, text: itemText(cleaned), queued: true, ...(attachment.commandMode === "prompt" ? { queuedByUser: true } : {}) }] };
    }
    // system
    const subtype = asStr(record.subtype);
    if (subtype === "api_error") {
        const raw = systemErrorText(record);
        if (isRetryingApiError(record)) {
            const attempt = typeof record.retryAttempt === "number" ? record.retryAttempt : undefined;
            const max = typeof record.maxRetries === "number" ? record.maxRetries : undefined;
            const progress = attempt !== undefined && max !== undefined ? `（${attempt}/${max}）` : "";
            const reason = modelFailureReason(raw) ?? publicFailureText(raw, "请求异常");
            return { items: [notice(baseId, ts, "info", `模型请求重试中${progress}：${reason}`)] };
        }
        return { items: [notice(baseId, ts, "error", raw)] };
    }
    if (subtype === "compact_boundary") {
        const { before, after } = claudeCompactUsage(record.compactMetadata);
        const label = before && after ? `${COMPACT_TEXT} · ${formatCompactTokens(before)} → ${formatCompactTokens(after)}` : COMPACT_TEXT;
        return { items: [notice(baseId, ts, "info", label)] };
    }
    if (subtype === "local_command") {
        const text = stripTags(asStr(record.content) ?? blocksText(record.content));
        if (!text)
            return none;
        return { items: [notice(baseId, ts, "info", text)] };
    }
    return none;
}
function stripTags(text) {
    return text
        .replace(/<\/?[a-z][\w-]*>/gi, " ")
        .replace(/[ \t]+/g, " ")
        .replace(/\s*\n\s*/g, "\n")
        .trim();
}
/** True when Claude's `system/api_error` record is an intermediate SDK retry rather than a terminal failure. */
export function isRetryingApiError(record) {
    const attempt = typeof record.retryAttempt === "number" ? record.retryAttempt : undefined;
    const max = typeof record.maxRetries === "number" ? record.maxRetries : undefined;
    if (attempt !== undefined && max !== undefined)
        return max > 0 && attempt < max;
    return attempt !== undefined && attempt > 0 && typeof record.retryInMs === "number" && record.retryInMs > 0;
}
function systemErrorText(record) {
    const direct = nonEmpty(record.content) ?? nonEmpty(record.message);
    if (direct)
        return direct;
    const error = record.error;
    if (typeof error === "string")
        return error;
    if (isRec(error)) {
        const inner = isRec(error.error) ? error.error : undefined;
        const deep = inner && isRec(inner.error) ? inner.error : undefined;
        const cause = isRec(error.cause) ? error.cause : undefined;
        const status = typeof error.status === "number" ? error.status : undefined;
        const innerType = nonEmpty(inner?.type);
        const kind = nonEmpty(deep?.type) ?? (innerType && innerType !== "error" ? innerType : undefined) ?? nonEmpty(error.type);
        const code = nonEmpty(error.code) ?? nonEmpty(cause?.code);
        const message = nonEmpty(deep?.message) ?? nonEmpty(inner?.message) ?? nonEmpty(error.message) ?? nonEmpty(cause?.message);
        const headParts = [];
        if (status !== undefined)
            headParts.push(`HTTP ${status}`);
        if (kind && (!message || !message.toLowerCase().includes(kind.toLowerCase())))
            headParts.push(kind);
        if (code && (!message || !message.toLowerCase().includes(code.toLowerCase())))
            headParts.push(code);
        const head = headParts.join(" ");
        if (head && message)
            return `${head}: ${message}`;
        if (message)
            return message;
        if (head)
            return head;
    }
    return "API error";
}
function claudeUser(record, message, ctx, baseId, ts) {
    const content = message?.content;
    const out = [];
    const texts = [];
    const images = [];
    let sawImage = false;
    if (typeof content === "string") {
        texts.push(content);
    }
    else if (Array.isArray(content)) {
        for (const block of content) {
            if (!isRec(block))
                continue;
            switch (block.type) {
                case "text":
                    // the desktop app sends its own context (worktree path, dates) as separate reminder blocks
                    if (typeof block.text === "string" && !SYSTEM_REMINDER_BLOCK.test(block.text))
                        texts.push(block.text);
                    break;
                case "image": {
                    sawImage = true;
                    const source = isRec(block.source) ? block.source : undefined;
                    const path = nonEmpty(source?.path) ?? nonEmpty(block.path) ?? (source?.type === "file" ? nonEmpty(source.file_path) : undefined);
                    if (path)
                        images.push(ctx.imageRef?.(ctx.offset, { kind: "file", value: path }) ?? path);
                    else if (source?.type === "base64" && typeof source.data === "string" && source.data && ctx.imageRef) {
                        images.push(ctx.imageRef(ctx.offset, { kind: "inline", value: source.data }));
                    }
                    break;
                }
                case "tool_result": {
                    const id = asStr(block.tool_use_id);
                    const text = blocksText(block.content, true);
                    const tool = completeTool(ctx, id, block.is_error === true ? "error" : "ok", text);
                    if (tool)
                        out.push(tool);
                    break;
                }
                default:
                    break;
            }
        }
    }
    // `/model` and other commands: their bookkeeping records are not the user's words
    if (texts.length > 0 && texts.every(isCliCommandRecord))
        texts.length = 0;
    let text = unwrapPastedContent(texts.join("\n\n"));
    const remote = unwrapInboxWords(text);
    if (remote && "stop" in remote) {
        out.unshift(notice(baseId, ts, "info", REMOTE_STOP_TEXT));
        return out;
    }
    if (remote)
        text = remote.text;
    text = cleanUserText(text);
    const extracted = extractImagePaths(text);
    text = extracted.text;
    // Claude may include both the pasted bytes and a textual source marker for the same image.
    if (!ctx.imageRef || !images.length) {
        images.push(...extracted.images.map(value => ctx.imageRef?.(ctx.offset, { kind: "marker", value }) ?? value));
    }
    if (text.trim() === "" && images.length === 0 && sawImage)
        text = "[image]";
    if (text.trim() !== "" || images.length > 0) {
        const user = { kind: "user", id: baseId, ts, text: itemText(text) };
        if (images.length > 0)
            user.images = images.slice(0, 20);
        if (record.isQueued === true)
            user.queued = true;
        out.unshift(user);
    }
    return out;
}
function claudeAssistant(record, message, ctx, uuid, ts) {
    const row = {};
    const model = nonEmpty(message?.model);
    if (model && !model.startsWith("<"))
        row.model = model;
    const result = (items) => (row.model ? { items, row } : { items });
    const content = message?.content;
    const idFor = (index) => clipId(uuid ? `${uuid}:${index}` : fallbackId(ctx, index));
    if (record.isApiErrorMessage === true) {
        const text = blocksText(content) || "API error";
        return result([notice(idFor(0), ts, "error", text)]);
    }
    const blocks = typeof content === "string" ? [{ type: "text", text: content }] : Array.isArray(content) ? content : [];
    const items = [];
    blocks.forEach((block, index) => {
        if (!isRec(block))
            return;
        switch (block.type) {
            case "text": {
                const text = asStr(block.text);
                if (text && text.trim()) {
                    const reason = message?.stop_reason;
                    const phase = reason === "tool_use" ? "commentary" : reason === "end_turn" || reason === "stop_sequence" ? "final" : undefined;
                    items.push({ kind: "assistant", id: idFor(index), ts, text: itemText(text), ...(phase && { replyPhase: phase }) });
                }
                break;
            }
            case "thinking": {
                const text = asStr(block.thinking) ?? asStr(block.text);
                if (text && text.trim())
                    items.push({ kind: "thinking", id: idFor(index), ts, text: summary(text) });
                break;
            }
            case "tool_use": {
                const name = asStr(block.name) ?? "tool";
                const questions = name === ASK_USER_QUESTION_TOOL ? parseAskQuestions(block.input) : null;
                const edits = questions ? undefined : toolEdits(name, block.input);
                const tool = {
                    kind: "tool",
                    id: idFor(index),
                    ts,
                    name: truncateUtf8(name, 200),
                    input: questions ? summary(questions.map((entry) => entry.question).join("\n")) : summarizeInput(block.input),
                    status: "running",
                    ...(edits ? { edits } : {}),
                };
                registerTool(ctx, asStr(block.id), tool);
                items.push(ctx.shareTools ? tool : { ...tool });
                break;
            }
            default:
                break;
        }
    });
    return result(items);
}
// ---------------------------------------------------------------------------
// Codex
/** Returns the lower-cased type with separators removed: `UserMessage`,
 * `user_message` and `userMessage` all become `usermessage`. */
function norm(value) {
    return typeof value === "string" ? value.toLowerCase().replace(/[_-]/g, "") : "";
}
const CODEX_INJECTED_USER = /^\s*(<environment_context>|<user_instructions>|<turn_aborted>|<permissions instructions>|# AGENTS\.md instructions|<INSTRUCTIONS>)/;
/** A Codex app answer to `request_user_input_async` (the reply envelope) as the person's message: the answers alone. */
function codexReplyItem(id, ts, text) {
    const rows = parseCodexQuestionReply(text);
    if (!rows)
        return null;
    const answers = rows.map((row) => row.answer.trim()).filter(Boolean).join("\n");
    return { items: answers ? [{ kind: "user", id, ts, text: itemText(answers) }] : [] };
}
function codexSubagentNotification(text) {
    const match = /^\s*<subagent_notification>([\s\S]*?)<\/subagent_notification>\s*$/.exec(text);
    if (!match)
        return undefined;
    try {
        const parsed = JSON.parse(match[1].trim());
        if (!isRec(parsed) || typeof parsed.agent_path !== "string")
            return undefined;
        const status = isRec(parsed.status) ? Object.keys(parsed.status)[0] : typeof parsed.status === "string" ? parsed.status : undefined;
        return cliTaskEnd(parsed.agent_path, status);
    }
    catch {
        return undefined;
    }
}
export function codexRecordToItems(record, ctx) {
    const none = { items: [] };
    if (!isRec(record))
        return none;
    const type = asStr(record.type);
    const payload = isRec(record.payload) ? record.payload : undefined;
    if (!type || !payload)
        return none;
    const ts = parseTs(record.timestamp, ctx.fallbackTs);
    switch (type) {
        case "turn_context": {
            const model = nonEmpty(payload.model);
            return model ? { items: [], row: { model } } : none;
        }
        case "compacted":
        case "event_msg":
            if (type === "compacted" || payload.type === "context_compacted") {
                return isCodexCompactRecord(record) ? { items: [notice(fallbackId(ctx), ts, "info", COMPACT_TEXT)] } : none;
            }
            return codexEvent(payload, ctx, ts);
        case "response_item":
            return ctx.codexV2 ? none : codexResponseItem(payload, ctx, ts);
        default:
            return none; // session_meta, world_state, unknown
    }
}
function codexEvent(payload, ctx, ts) {
    const none = { items: [] };
    const kind = asStr(payload.type);
    switch (kind) {
        case "task_started":
        case "turn_started":
        case "task_complete":
        case "turn_complete":
        case "turn_aborted": {
            const phase = kind === "task_started" || kind === "turn_started" ? "started"
                : kind === "task_complete" || kind === "turn_complete" ? "ended" : "aborted";
            const turnId = nonEmpty(payload.turn_id);
            return { items: [{ kind: "turn", id: clipId(turnId ? `${turnId}:${phase}` : fallbackId(ctx)), ts, phase }] };
        }
        case "item_completed":
            return ctx.codexV2 && isRec(payload.item) ? codexThreadItem(payload.item, ctx, ts) : none;
        default:
            return none; // agent_message, user_message, token_count, ...
    }
}
function codexToolStatus(item) {
    const status = norm(item.status);
    if (status === "failed" || status === "error" || status === "declined" || status === "cancelled")
        return "error";
    if (status === "inprogress" || status === "running" || status === "pending")
        return "running";
    const exit = item.exit_code ?? item.exitCode;
    if (typeof exit === "number" && exit !== 0)
        return "error";
    return "ok";
}
function codexImage(part, ctx) {
    const kind = norm(part.type);
    if (kind === "localimage" && nonEmpty(part.path)) {
        const value = String(part.path);
        return ctx.imageRef?.(ctx.offset, { kind: "file", value }) ?? value;
    }
    const url = part.image_url ?? part.imageUrl ?? part.url;
    if ((kind === "inputimage" || kind === "image") && typeof url === "string" && ctx.imageRef) {
        const prefix = /^data:image\/[\w.+-]+;base64,/i.exec(url);
        if (prefix)
            return ctx.imageRef(ctx.offset, { kind: "inline", value: url.slice(prefix[0].length) });
    }
    return undefined;
}
function codexUserText(item, ctx) {
    const images = [];
    const texts = [];
    const content = item.content;
    if (Array.isArray(content)) {
        for (const part of content) {
            if (!isRec(part))
                continue;
            const t = norm(part.type);
            if (t === "text" || t === "inputtext") {
                const text = asStr(part.text);
                if (text)
                    texts.push(text);
            }
            else {
                const image = codexImage(part, ctx);
                if (image)
                    images.push(image);
            }
        }
    }
    else if (typeof item.message === "string") {
        texts.push(item.message);
    }
    else if (typeof item.text === "string") {
        texts.push(item.text);
    }
    return { text: texts.join("\n\n"), images };
}
function codexAgentText(item) {
    if (typeof item.text === "string")
        return item.text;
    if (typeof item.message === "string")
        return item.message;
    return blocksText(item.content);
}
function stringList(value) {
    if (typeof value === "string")
        return [value];
    if (!Array.isArray(value))
        return [];
    const out = [];
    for (const entry of value) {
        if (typeof entry === "string")
            out.push(entry);
        else if (isRec(entry) && typeof entry.text === "string")
            out.push(entry.text);
    }
    return out;
}
function codexReply(item, id, ts, text) {
    const phase = norm(item.phase);
    const replyPhase = phase === "commentary" ? "commentary" : phase === "finalanswer" ? "final" : undefined;
    return { items: text.trim() ? [{ kind: "assistant", id, ts, text: itemText(text), ...(replyPhase && { replyPhase }) }] : [] };
}
function generatedImage(item, ctx, id, ts) {
    if (!ctx.imageRef)
        return { items: [] };
    const result = nonEmpty(item.result);
    const file = nonEmpty(item.saved_path) ?? nonEmpty(item.savedPath);
    const source = result ? { kind: "inline", value: result.replace(/^data:image\/[\w.+-]+;base64,/i, "") }
        : file ? { kind: "markdown", value: file } : undefined;
    return { items: source ? [{ kind: "assistant", id, ts, replyPhase: "artifact", text: `![生成图片](${ctx.imageRef(ctx.offset, source)})` }] : [] };
}
function codexThreadItem(item, ctx, ts) {
    const none = { items: [] };
    const kind = norm(item.type);
    const nativeId = nonEmpty(item.id);
    const id = clipId(nativeId ?? fallbackId(ctx));
    switch (kind) {
        case "imagegeneration":
        case "imagegenerationcall":
            return generatedImage(item, ctx, id, ts);
        case "usermessage": {
            const { text: rawText, images } = codexUserText(item, ctx);
            const text = cleanUserText(rawText);
            if (text.trimStart().startsWith("<subagent_notification>")) {
                const task = codexSubagentNotification(text);
                return task ? { items: [cliTaskNotice(id, ts, task)] } : none;
            }
            const answered = codexReplyItem(id, ts, text);
            if (answered)
                return answered;
            if (text.trim() === "" && images.length === 0)
                return none;
            const user = { kind: "user", id, ts, text: itemText(text) };
            if (images.length > 0)
                user.images = images.slice(0, 20);
            return { items: [user] };
        }
        case "agentmessage": {
            return codexReply(item, id, ts, codexAgentText(item));
        }
        case "reasoning": {
            const parts = [...stringList(item.summary_text), ...stringList(item.summary)];
            const text = parts.join("\n").trim() || [...stringList(item.content), ...stringList(item.raw_content)].join("\n").trim();
            return text ? { items: [{ kind: "thinking", id, ts, text: summary(text) }] } : none;
        }
        case "commandexecution": {
            const command = item.command;
            const out = asStr(item.aggregated_output) ?? asStr(item.aggregatedOutput) ?? asStr(item.output) ?? asStr(item.stdout);
            return { items: [codexTool(id, ts, "shell", summarizeInput({ command }), codexToolStatus(item), out)] };
        }
        case "mcptoolcall": {
            const server = asStr(item.server);
            const tool = asStr(item.tool) ?? asStr(item.name) ?? "tool";
            const name = server ? `${server}.${tool}` : tool;
            const err = isRec(item.error) ? (asStr(item.error.message) ?? jsonText(item.error)) : asStr(item.error);
            const text = err ?? (item.result === undefined || item.result === null ? undefined : jsonText(item.result));
            const status = err ? "error" : codexToolStatus(item);
            return { items: [codexTool(id, ts, name, summarizeInput(item.arguments ?? item.input), status, text)] };
        }
        case "filechange": {
            const changes = Array.isArray(item.changes) ? item.changes.filter(isRec) : isRec(item.changes) ? Object.entries(item.changes).map(([path, change]) => ({ path, ...(isRec(change) ? change : {}) })) : [];
            const paths = changes.map((c) => asStr(c.path)).filter((p) => !!p);
            const diffs = changes.map((c) => asStr(c.diff) ?? asStr(c.unified_diff) ?? asStr(c.content)).filter((d) => !!d);
            return { items: [codexTool(id, ts, "apply_patch", summary(paths.join("\n")), codexToolStatus(item), diffs.join("\n") || undefined)] };
        }
        case "imageview":
            return { items: [codexTool(id, ts, "view_image", summarizeInput(item.path ?? item.image_path), codexToolStatus(item), undefined)] };
        case "extension": {
            const name = asStr(item.name) ?? asStr(item.tool) ?? asStr(item.extension) ?? "extension";
            return { items: [codexTool(id, ts, name, summarizeInput(item.arguments ?? item.input ?? item.params), codexToolStatus(item), item.output === undefined ? undefined : jsonText(item.output))] };
        }
        case "contextcompaction":
            if (!isSuccessfulCodexCompactItem(item))
                return none;
            return { items: [notice(id, ts, "info", COMPACT_TEXT)] };
        case "subagentactivity": {
            const label = asStr(item.description) ?? asStr(item.name) ?? asStr(item.agent_name) ?? asStr(item.status) ?? "";
            if (item.status)
                return { items: [codexTool(id, ts, "Agent", summary(label), codexToolStatus(item), undefined)] };
            return { items: [notice(id, ts, "info", label ? `子 Agent：${label}` : "子 Agent 活动")] };
        }
        default:
            return none;
    }
}
/** One Codex v2 thread item (the App's database rows and the shared daemon's notifications) as items. */
export function codexThreadItemToItems(item, ctx, ts) {
    return isRec(item) ? codexThreadItem(item, { ...ctx, codexV2: true }, ts).items.map(entry => localImageLinks(entry, ctx)) : [];
}
function codexTool(id, ts, name, input, status, text) {
    const tool = { kind: "tool", id, ts, name: truncateUtf8(name, 200), input, status };
    if (text !== undefined && text !== "")
        tool.output = output(text);
    return tool;
}
function codexResponseItem(payload, ctx, ts) {
    const none = { items: [] };
    const kind = asStr(payload.type);
    const nativeId = nonEmpty(payload.id);
    const id = clipId(nativeId ?? fallbackId(ctx));
    switch (kind) {
        case "image_generation_call":
            return generatedImage(payload, ctx, id, ts);
        case "message": {
            const role = payload.role;
            if (role !== "user" && role !== "assistant")
                return none;
            const content = Array.isArray(payload.content) ? payload.content : [];
            const texts = [];
            const images = [];
            for (const part of content) {
                if (!isRec(part))
                    continue;
                const t = norm(part.type);
                if ((t === "inputtext" || t === "outputtext" || t === "text") && typeof part.text === "string")
                    texts.push(part.text);
                else if (role === "user") {
                    const image = codexImage(part, ctx);
                    if (image)
                        images.push(image);
                }
            }
            const text = texts.join("\n\n");
            if (role === "user") {
                const userBody = cleanUserText(text);
                if (userBody.trimStart().startsWith("<subagent_notification>")) {
                    const task = codexSubagentNotification(userBody);
                    return task ? { items: [cliTaskNotice(id, ts, task)] } : none;
                }
                if (CODEX_INJECTED_USER.test(userBody))
                    return none;
                const answered = codexReplyItem(id, ts, userBody);
                if (answered)
                    return answered;
                if (userBody.trim() === "" && images.length === 0)
                    return none;
                const user = { kind: "user", id, ts, text: itemText(userBody) };
                if (images.length > 0)
                    user.images = images.slice(0, 20);
                return { items: [user] };
            }
            return codexReply(payload, id, ts, text);
        }
        case "reasoning": {
            const text = stringList(payload.summary).join("\n").trim();
            return text ? { items: [{ kind: "thinking", id, ts, text: summary(text) }] } : none;
        }
        case "function_call":
        case "custom_tool_call":
        case "local_shell_call": {
            const callId = nonEmpty(payload.call_id) ?? nativeId;
            let input = payload.arguments ?? payload.input;
            if (kind === "local_shell_call")
                input = isRec(payload.action) ? payload.action : input;
            if (typeof input === "string") {
                try {
                    input = JSON.parse(input);
                }
                catch {
                    // keep the raw string
                }
            }
            const name = kind === "local_shell_call" ? "shell" : (asStr(payload.name) ?? "tool");
            const asked = name === CODEX_ASYNC_QUESTION_TOOL ? parseCodexAsyncQuestions(input) : null;
            const edits = asked ? undefined : toolEdits(name, input);
            const tool = {
                kind: "tool",
                id: clipId(callId ?? fallbackId(ctx)),
                ts,
                name: truncateUtf8(name, 200),
                input: asked ? summary(asked.map((entry) => entry.title).join("\n")) : summarizeInput(input),
                status: "running",
                ...(edits ? { edits } : {}),
            };
            registerTool(ctx, callId, tool);
            return { items: [ctx.shareTools ? tool : { ...tool }] };
        }
        case "function_call_output":
        case "custom_tool_call_output": {
            const callId = nonEmpty(payload.call_id);
            const { text, failed } = codexOutputText(payload.output);
            const tool = completeTool(ctx, callId, failed ? "error" : "ok", text);
            return tool ? { items: [tool] } : none;
        }
        case "web_search_call": {
            const action = isRec(payload.action) ? payload.action : undefined;
            const query = asStr(action?.query) ?? asStr(payload.query) ?? "";
            const status = codexToolStatus(payload);
            return { items: [codexTool(id, ts, "web_search", summary(query), status, undefined)] };
        }
        default:
            return none;
    }
}
/** Function outputs are a string, often JSON `{output, metadata:{exit_code}}`,
 * or `{content, success}`. */
function codexOutputText(value) {
    let data = value;
    if (typeof value === "string") {
        if (value.trimStart().startsWith("{")) {
            try {
                data = JSON.parse(value);
            }
            catch {
                return { text: value, failed: false };
            }
        }
        else
            return { text: value, failed: false };
    }
    if (isRec(data)) {
        const text = asStr(data.output) ?? asStr(data.content) ?? blocksText(data.content) ?? "";
        const metadata = isRec(data.metadata) ? data.metadata : undefined;
        const exit = metadata?.exit_code ?? data.exit_code;
        const failed = data.success === false || (typeof exit === "number" && exit !== 0);
        return { text: text || jsonText(data), failed };
    }
    return { text: jsonText(data), failed: false };
}
