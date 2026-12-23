// Shared contract for Agent mode ("cli-agent"): the session rows, items,
// device protocol (DCP `cli.*`), browser WebSocket messages, limits and the
// strict parsers every side runs on whatever arrives off the wire. Pure
// TypeScript with no Node-only APIs, so Core, the device and the web client
// import the same file. Every parse* function returns null on any invalid
// input and never throws; objects are rebuilt field by field, so unknown
// extra keys are dropped and nothing from the wire is aliased.
//
// Design: docs/design/agent-mode.md. Plan: docs/plans/2026-11-15-agent-mode-implementation.md.
import { parseTeamDeviceConfig, parseTeamRun, parseTeamStartMeta, parseTeamRuns, } from "./cli-team.ts";
import { DISPATCH_DONE_WHEN_MAX, isDispatchCheckItem } from "./cli-dispatch.ts";
import { parseCliOssDownload } from "./cli-oss.ts";
import { TURN_BYTES } from "./cli-timeline.ts";
import { parseSecretCardView } from "./secrets.ts";
import { parseToolEdits } from "./cli-tool-edits.ts";
import { CLI_ACCOUNT_LIMITS, isCliAccountId, parseCliAccountUpsertInput, parseCliAccountView, parseCliAccountViews, parseCliAuthFlowView, parseCliAuthStartInput, parseCliAuthSubmitInput, } from "./cli-accounts.ts";
export * from "./cli-accounts.ts";
// ---------------------------------------------------------------------------
// Constants
export const CLI_AGENTS_PROTOCOL_VERSION = 1;
export const HERDR_CORE_VERSION = "0.1.21";
/** One item's text-ish limits. Byte limits are applied by the device with
 * truncateUtf8; the parsers cap the same numbers as UTF-16 units, which is
 * never stricter than a byte cap the device already honoured. */
export const MAX_SEND_TEXT = 32 * 1024;
export const TOOL_OUTPUT_MAX = 64 * 1024;
export const SUMMARY_MAX = 2 * 1024;
/** live process commentary shown while a turn is running */
export const TURN_PREVIEW_MAX = 32 * 1024;
/** user and assistant text; larger replies are cut by the device */
export const ITEM_TEXT_MAX = 256 * 1024;
export const PAGE_SIZE = 40;
export const CONVERSATION_TURNS = 20;
export const DETAIL_PAGE_SIZE = 50;
export const CORE_ITEM_CACHE = 300;
export const MAX_ITEMS_PER_MESSAGE = 200;
export const TERM_DEFAULT = { cols: 120, rows: 36 };
export const TERM_LIMITS = { minCols: 20, maxCols: 500, minRows: 5, maxRows: 200 };
export const TERM_HISTORY = 2000;
export const STREAM_INITIAL_CREDIT = 256 * 1024;
export const CORE_STREAM_BUFFER_MAX = 1024 * 1024;
export const FRAME_PAYLOAD_MAX = 64 * 1024;
export const CREDIT_CHUNK = 32 * 1024;
export const WS_PING_MS = 20_000;
export const WS_PONG_TIMEOUT_MS = 45_000;
export const SCAN_LIVE_MS = 2000;
export const SCAN_HISTORY_MS = 15_000;
export const HISTORY_DAYS = 14;
export const MAX_SESSIONS = 1000;
export const SESSIONS_COALESCE_MS = 500;
/** Size caps the parsers enforce on session rows and messages. */
export const CLI_LIMITS = {
    title: 300,
    cwd: 4096,
    configDir: 4096,
    gitBranch: 300,
    waitingFor: 300,
    terminal: 512,
    model: 200,
    cliVersion: 100,
    nativeId: 200,
    deviceId: 128,
    itemId: 200,
    toolName: 200,
    noticeText: 4096,
    imagePath: 4096,
    images: 20,
    opId: 64,
    req: 64,
    reason: 200,
    message: 1000,
    deviceName: 200,
    devices: 200,
    /** rows in a browser `list` across all of the user's devices */
    listSessions: 5000,
    /** Default wire limit. Long operations also accept their configured timeout. */
    deadlineMs: 120_000,
    /** pending permission / question requests (cli.request) */
    requestId: 128,
    requestTool: 200,
    requestOptions: 20,
    requestOption: 200,
    requestQuestions: 8,
    requestQuestion: 1000,
    requestDescription: 1000,
    /** the tool's arguments as shown on a permission card */
    requestDetail: 4000,
    requestAnswer: 4096,
    /** error text a cli.turn carries (it may name a usage-limit reset time) */
    turnError: 1000,
    answerMessage: 2000,
    requestsPerSession: 50,
    /** single-line next-step suggestion shown in the composer */
    suggestion: 240,
};
export const CLI_ENGINES = ["claude", "codex", "zcode", "agy"];
export const CLI_SESSION_STATES = ["running", "waiting", "idle", "stopped"];
export const CLI_LIVE_IN = ["nexbot", "terminal", "desktop", "background"];
export const CLI_SEND_VIA = ["terminal", "inbox", "daemon", "host", "acp"];
export const CLI_DELIVERY_ACTIONS = ["send", "queue", "steer"];
export const CLI_DELIVERY = ["confirmed", "unconfirmed"];
export function isCliEngine(value) {
    return CLI_ENGINES.includes(value);
}
// A native id ends up in `--resume <id>` and in file names, so it is a plain
// token that starts alphanumeric. Device ids are Core-generated tokens.
const NATIVE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._=-]*$/;
const DEVICE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
export function isCliNativeId(value) {
    return typeof value === "string" && value.length >= 1 && value.length <= CLI_LIMITS.nativeId && NATIVE_ID_RE.test(value);
}
export function isCliDeviceId(value) {
    return typeof value === "string" && value.length >= 1 && value.length <= CLI_LIMITS.deviceId && DEVICE_ID_RE.test(value);
}
/** Builds a ref. Throws a TypeError on an invalid engine or native id: both
 * come from our own scanners, so a bad one is a bug, not input. */
export function cliRef(engine, nativeId) {
    if (!isCliEngine(engine))
        throw new TypeError("invalid cli engine");
    if (!isCliNativeId(nativeId))
        throw new TypeError("invalid cli native id");
    return `${engine}:${nativeId}`;
}
export function parseCliRef(value) {
    if (typeof value !== "string" || value.length > CLI_LIMITS.nativeId + 8)
        return null;
    const parts = value.split(":");
    if (parts.length !== 2)
        return null;
    const [engine, nativeId] = parts;
    if (!isCliEngine(engine) || !isCliNativeId(nativeId))
        return null;
    return { engine, nativeId };
}
export function isCliRef(value) {
    return parseCliRef(value) !== null;
}
/** Throws a TypeError when the device id or ref is invalid. */
export function cliKey(deviceId, ref) {
    if (!isCliDeviceId(deviceId))
        throw new TypeError("invalid cli device id");
    if (!isCliRef(ref))
        throw new TypeError("invalid cli ref");
    return `${deviceId}:${ref}`;
}
export function parseCliKey(value) {
    if (typeof value !== "string" || value.length > CLI_LIMITS.deviceId + CLI_LIMITS.nativeId + 16)
        return null;
    const parts = value.split(":");
    if (parts.length !== 3)
        return null;
    const [deviceId, engine, nativeId] = parts;
    if (!isCliDeviceId(deviceId) || !isCliEngine(engine) || !isCliNativeId(nativeId))
        return null;
    return { deviceId, engine, nativeId, ref: `${engine}:${nativeId}` };
}
export function isCliKey(value) {
    return parseCliKey(value) !== null;
}
export const CLI_PLAN_STATES = ["done", "running", "todo", "failed"];
export const CLI_PLAN_LIMITS = { steps: 32, tasks: 16, title: 120 };
/** Only the newest delivered prompt of the live turn may be regenerated. A
 * projected turn can finish before discovery observes the idle transition. */
export function cliRegenerationTarget(items, active) {
    if (!active)
        return;
    const turn = items.at(-1)?.turnId;
    let target;
    for (let i = items.length - 1; i >= 0; --i) {
        const item = items[i];
        if (item.turnId !== turn)
            break;
        if (item.turnInfo && item.turnInfo.state !== "running")
            return;
        if (item.kind === "turn")
            return item.phase === "started" ? target : undefined;
        if (item.kind === "assistant" && item.replyPhase === "final")
            return;
        if (item.kind === "notice" && item.level === "error")
            return;
        if (item.kind !== "user" || item.queued || target)
            continue;
        if (isInterruptRecord(item.text) || /^\s*<!--\s*nexagent-team:/.test(item.text))
            return;
        target = item;
        if (!turn)
            break;
    }
    return target;
}
export function cliTaskEnd(id, status) {
    if (typeof id !== "string" || typeof status !== "string" || !/^[\w./:-]{1,128}$/.test(id))
        return undefined;
    switch (status.toLowerCase()) {
        case "completed": return { id, state: "completed" };
        case "failed":
        case "errored": return { id, state: "failed" };
        case "cancelled":
        case "canceled":
        case "stopped":
        case "shutdown":
        case "not_found": return { id, state: "cancelled" };
        default: return undefined;
    }
}
function cliTaskHeader(text) {
    return text.slice(0, 2048).split(/<(?:summary|result|output)>/, 1)[0];
}
function taskIdInHeader(header) {
    return header.match(/^\s*<task-notification>\s*<task-id>\s*([\w./:-]{1,128})\s*<\/task-id>/)?.[1];
}
export function parseCliTaskNotification(text) {
    const header = cliTaskHeader(text);
    const status = header.match(/<status>\s*([\w-]+)\s*<\/status>/)?.[1];
    return cliTaskEnd(taskIdInHeader(header), status);
}
export function cliTaskNotice(id, ts, taskEnd) {
    // V1 peers can still decode the notice, without receiving the original payload.
    return { kind: "notice", id, ts, level: "info", text: "", ...(taskEnd ? { taskEnd } : {}) };
}
export const CLI_AGENT_MESSAGE_TOOL = "AgentMessage";
function shortPeerId(value) {
    const cleaned = value
        .trim()
        .replace(/^uds:[/\\]+(?:\.[\\/]+pipe[\\/]+)?(?:LOCAL[\\/]+)?(?:cc-msg-)?/i, "")
        .replace(/^local_/i, "");
    if (/^[A-Za-z0-9_-]{12,}$/.test(cleaned))
        return cleaned.slice(0, 8);
    return cleaned;
}
export function formatCliAgentSender(source, from, name) {
    const cleanName = name?.trim();
    const cleanFrom = from?.trim();
    const shortFrom = cleanFrom ? shortPeerId(cleanFrom) : "";
    if (source === "session") {
        if (cleanName)
            return `会话 ${cleanName}`;
        if (shortFrom)
            return `会话 ${shortFrom}`;
        return "其他会话";
    }
    if (cleanName && cleanName.toLowerCase() !== "general-purpose" && cleanName !== cleanFrom) {
        return shortFrom && !cleanName.includes(shortFrom) ? `子 Agent ${cleanName} (${shortFrom})` : `子 Agent ${cleanName}`;
    }
    if (shortFrom)
        return `子 Agent ${shortFrom}`;
    return "子 Agent";
}
function xmlAttr(attrs, name) {
    const match = new RegExp(`(?:^|\\s)${name}="([^"<>\\n]+)"`).exec(attrs);
    return match?.[1]?.trim() || undefined;
}
export function parseCliAgentMessage(text) {
    const agent = /^\s*<agent-message\b([^>\n]*)>([\s\S]*?)<\/agent-message>\s*$/.exec(text);
    if (agent) {
        const from = xmlAttr(agent[1] ?? "", "from");
        const name = xmlAttr(agent[1] ?? "", "name") ?? xmlAttr(agent[1] ?? "", "from-name");
        const body = (agent[2] ?? "").trim();
        if (!from || !body)
            return undefined;
        return { source: "agent", sender: formatCliAgentSender("agent", from, name) ?? "子 Agent", body };
    }
    const teammate = /^\s*<teammate-message\b([^>\n]*)>([\s\S]*?)<\/teammate-message>\s*$/.exec(text);
    if (teammate) {
        const id = xmlAttr(teammate[1] ?? "", "teammate_id");
        const body = (teammate[2] ?? "").trim();
        if (!id || !body)
            return undefined;
        return { source: "agent", sender: formatCliAgentSender("agent", id) ?? "子 Agent", body };
    }
    const session = /^\s*(?:Another Claude session sent a message(?:\s+while you were working)?:\s*\n)?<cross-session-message\b([^>\n]*)>([\s\S]*?)<\/cross-session-message>\s*$/.exec(text);
    if (session) {
        const attrs = session[1] ?? "";
        const from = xmlAttr(attrs, "from");
        const fromName = xmlAttr(attrs, "from-name") ?? xmlAttr(attrs, "name");
        const body = (session[2] ?? "").trim();
        if ((!from && !fromName) || !body)
            return undefined;
        // NexBot's own remote inbox messages use `[NexBot]` preambles and belong to the user, not peer traffic.
        if (body.startsWith("[NexBot]") || body.startsWith("[NexBot 远程"))
            return undefined;
        return { source: "session", sender: formatCliAgentSender("session", from, fromName) ?? "其他会话", body };
    }
    return undefined;
}
export function cliAgentMessageItem(id, ts, message) {
    return {
        kind: "tool",
        id,
        ts,
        name: CLI_AGENT_MESSAGE_TOOL,
        input: truncateUtf8(message.sender, SUMMARY_MAX),
        status: "ok",
        output: truncateUtf8(message.body, TOOL_OUTPUT_MAX),
    };
}
export function normalizeCliTaskItem(item) {
    const withSeq = (next) => (item.seq !== undefined ? { ...next, seq: item.seq } : next);
    if (item.kind === "notice" && item.taskEnd)
        return item.text ? withSeq(cliTaskNotice(item.id, item.ts, item.taskEnd)) : item;
    if (item.kind !== "user" && item.kind !== "notice")
        return item;
    const trimmed = item.text.trimStart();
    if (trimmed.startsWith("<task-notification>")) {
        if (item.kind === "notice" && item.level === "info")
            return withSeq(cliTaskNotice(item.id, item.ts, parseCliTaskNotification(item.text)));
        if (item.kind === "user" && !item.queuedByUser && !item.images?.length) {
            const head = cliTaskHeader(item.text);
            const hasTaskId = !!taskIdInHeader(head);
            const hasToolUseId = /<tool-use-id>[^<]+<\/tool-use-id>/.test(head);
            const hasOutputFile = /<output-file>[^<]+<\/output-file>/.test(head);
            // Cached queued notifications (V1) or non-meta Claude task-notification records lack origin provenance.
            // Require runtime metadata fields so plain user-pasted XML stays visible as user text.
            if (hasTaskId && (item.queued ? (hasToolUseId || hasOutputFile) : (hasToolUseId && hasOutputFile))) {
                return withSeq(cliTaskNotice(item.id, item.ts, parseCliTaskNotification(head)));
            }
        }
        return item;
    }
    if (item.kind === "user" && !item.images?.length) {
        const peer = parseCliAgentMessage(item.text);
        if (peer)
            return withSeq(cliAgentMessageItem(item.id, item.ts, peer));
    }
    return item;
}
// ---------------------------------------------------------------------------
// Turn ends and pending requests (design sections 8 and 9)
/** Assistant blocks after an open turn boundary are still streaming. Older
 * transcript formats can lack markers, so a later user message also closes it. */
export function completedCliReplies(items, active) {
    const complete = new Set();
    let closed = !active;
    for (let i = items.length - 1; i >= 0; i--) {
        const item = normalizeCliTaskItem(items[i]);
        if (item.kind === "assistant" && closed)
            complete.add(item.id);
        if (item.kind === "user")
            closed = true;
        if (item.kind === "turn")
            closed = item.phase !== "aborted";
    }
    return complete;
}
/** Assistant blocks that have finished streaming and can be auto-translated.
 * Unlike turn-level completion, a block already followed by a tool/thinking/next
 * assistant block, or explicitly marked commentary/final, or paused in waiting
 * state, will not grow further and can translate immediately. */
export function translatableCliReplies(items, running) {
    const ready = new Set();
    let settled = !running;
    let aborted = false;
    for (let i = items.length - 1; i >= 0; i--) {
        const item = normalizeCliTaskItem(items[i]);
        if (item.kind === "turn") {
            aborted = item.phase === "aborted";
            settled = !aborted;
            continue;
        }
        if (item.kind === "user") {
            aborted = false;
            settled = true;
            continue;
        }
        if (item.kind === "assistant") {
            if (!aborted && (settled || item.replyPhase === "final" || item.replyPhase === "commentary" || item.replyPhase === "artifact")) {
                ready.add(item.id);
            }
            if (!aborted)
                settled = true;
            continue;
        }
        if (!aborted)
            settled = true;
    }
    return ready;
}
const LITERAL_PROSE_LINE = /^(?:\s*\||\s*(?:diff --git |index [0-9a-f]+\.\.|[+-]{3} |@@ |[+-](?=\S)|[$%]\s+|(?:INFO|WARN|ERROR|DEBUG|TRACE)(?:\s|:)|\d{4}-\d{2}-\d{2}[ T]\d\d:))/;
const LIST_ITEM_PROSE_LINE = /^\s*(?:[-*+]|\d+[.)])\s/;
const INLINE_NON_PROSE = /(?<!`)(`+)(?!`)[\s\S]*?(?<!`)\1(?!`)|\]\((?:[^()\r\n]|\([^()\r\n]*\))*\)|\]\[[^\]\r\n]*\]|<\/?[A-Za-z][^>\r\n]*>|https?:\/\/[^\s<>()]+|(?:[A-Za-z]:[\\/]|~[\\/]|\.{1,2}[\\/]|(?<![\w:/])\/)[\w@.~-][^\s`"'<>),;]*|[\w@.-]+(?:[\\/][\w@.-]+)+|(?<![\w/\\])(?:\.?[\w-]+(?:\.[\w-]+)*)\.(?:tsx?|jsx?|mjs|cjs|json|md|mdx|css|scss|less|html?|xml|svg|png|jpe?g|webp|gif|py|rs|go|java|kts?|swift|c|cpp|h|hpp|sh|zsh|bash|ps1|bat|cmd|ya?ml|toml|ini|env|lock|sql|sqlite3?|db|txt|log|csv|pdf|exe|apk|ipa|dmg|zip|tar|gz|plist|pbxproj|xcodeproj|xcworkspace)\b|(?<![\w.-])\.(?:env|gitignore|dockerignore|npmrc|eslintrc|prettierrc)(?:\.[\w-]+)*\b|\b(?:Dockerfile|Makefile|Procfile)\b|(?<![\w-])--[A-Za-z][\w-]*|\b(?:[0-9a-f]{7,40}|[A-Z][A-Z_0-9]{2,})\b/g;
const HAN_CHAR = /\p{Script=Han}/gu;
const LETTER_CHAR = /\p{L}/gu;
export const CLI_TRANSLATION_POLICY_VERSION = 2;
function stripCliProseLines(source) {
    const out = [];
    let fence;
    for (const line of source.split(/\r?\n/)) {
        const mark = /^[ \t]*(`{3,}|~{3,})/.exec(line)?.[1];
        if (fence) {
            if (mark && mark[0] === fence[0] && mark.length >= fence.length && /^[ \t]*[`~]+[ \t]*$/.test(line))
                fence = undefined;
            continue;
        }
        if (mark) {
            fence = mark;
            continue;
        }
        if (/^(?: {4}|\t)/.test(line) && !LIST_ITEM_PROSE_LINE.test(line))
            continue;
        if (isCliLiteralLine(line))
            continue;
        const cleaned = line.replace(INLINE_NON_PROSE, " ").trim();
        if (cleaned)
            out.push(cleaned);
    }
    return out;
}
const COMMAND_START = /^(?:git|npm|pnpm|yarn|npx|bun|node|python|pip|cargo|docker|kubectl|curl|sudo)\s/;
export function isCliLiteralLine(line) {
    return LITERAL_PROSE_LINE.test(line) || COMMAND_START.test(line.trimStart());
}
const ENGLISH_PHRASE = /(?<![A-Za-z'’-])[A-Za-z]+(?:['’-][A-Za-z]+)*(?:[ \t]+[A-Za-z]+(?:['’-][A-Za-z]+)*){2,}/g;
const SENTENCE_WORD = /\b(?:a|an|the|this|that|i|we|you|it|is|are|was|were|will|can|please)\b/i;
// In Chinese replies, Latin character counts alone give long product names more
// weight than whole sentences. Require a clause, not isolated labels or commands.
function hasEnglishProse(prose) {
    if (!/[a-z]{3,}/i.test(prose))
        return false;
    if (!/\p{Script=Han}/u.test(prose))
        return true;
    for (const [phrase] of prose.matchAll(ENGLISH_PHRASE)) {
        if (COMMAND_START.test(phrase))
            continue;
        const words = phrase.split(/[ \t]+/);
        if (words.length === 3 && !SENTENCE_WORD.test(phrase))
            continue;
        if (words.filter(word => /^[a-z]/.test(word)).length >= 2)
            return true;
    }
    return false;
}
/** Core owns the semantic decision. Clients only exclude text with no candidate prose. */
export function hasCliTranslationText(source) {
    return stripCliProseLines(source).some(line => /[a-z]{3,}/i.test(line));
}
export function hasTranslatableEnglishCandidate(source) {
    return hasEnglishProse(stripCliProseLines(source).join("\n"));
}
export function canOfferManualCliTranslation(source) {
    const prose = stripCliProseLines(source).join("\n");
    if (!hasEnglishProse(prose))
        return false;
    const letters = prose.match(LETTER_CHAR)?.length ?? 0;
    const han = prose.match(HAN_CHAR)?.length ?? 0;
    return han * 2 < letters;
}
export const CLI_TURN_REASONS = ["end", "error", "interrupted"];
export const CLI_SUGGESTION_SOURCES = ["native", "core"];
/** Normalizes a next-step suggestion into a single trimmed line capped to `CLI_LIMITS.suggestion` UTF-16 units. */
export function normalizeCliSuggestion(value) {
    const singleLine = value.replace(/[\p{Cc}\p{Zl}\p{Zp}]+/gu, " ").replace(/\s+/g, " ").trim();
    if (singleLine.length <= CLI_LIMITS.suggestion)
        return singleLine;
    let clipped = singleLine.slice(0, CLI_LIMITS.suggestion);
    const lastCode = clipped.charCodeAt(clipped.length - 1);
    if (lastCode >= 0xd800 && lastCode <= 0xdbff)
        clipped = clipped.slice(0, -1);
    return clipped.trimEnd();
}
export const CLI_REQUEST_KINDS = ["permission", "question", "secret-fill", "secret-reveal"];
export const CLI_REQUEST_RESOLVED_BY = ["terminal", "timeout", "nexbot", "gone"];
/** The sole pending Claude question can be replaced with guidance. */
export function cliQuestionToSteer(requests) {
    const [request] = requests;
    return requests.length === 1 && request?.kind === "question" && request.tool === "AskUserQuestion" ? request.id : undefined;
}
export const CLI_ATTENTION_PHASES = [
    "error",
    "needs_you",
    "decide",
    "asked",
    "done",
    "working",
    "dispatched",
    "reviewing",
    "idle",
];
export const CLI_ATTENTION_DISPATCH_STATUSES = ["running", "reviewing", "needs_user"];
export const CLI_SEEN_SOURCES = ["explicit", "desktop-auto", "mobile"];
export const CLI_ERROR_CODES = [
    "disabled",
    "paused",
    "hc_unavailable",
    "hc_version",
    "cli_missing",
    "cwd_missing",
    "not_found",
    "not_in_terminal",
    "stopped",
    "open_elsewhere",
    "read_only",
    "too_large",
    "invalid",
    "busy",
    "turn_changed",
    "conflict",
    "device_offline",
    "unknown",
];
export const CLI_ERROR_TEXT = {
    disabled: "Agent 会话已关闭",
    paused: "本机控制已暂停",
    hc_unavailable: "终端组件不可用",
    hc_version: "终端组件版本不符",
    cli_missing: "找不到所选运行工具",
    cwd_missing: "工作目录不存在",
    not_found: "会话不存在",
    not_in_terminal: "会话正在电脑其他窗口打开，关闭后可继续",
    stopped: "会话已停止",
    open_elsewhere: "这个会话正在电脑上运行",
    read_only: "只看，不能输入",
    too_large: "内容太长",
    invalid: "参数不合法",
    busy: "上一个操作还没完成",
    turn_changed: "目标轮次已经结束",
    conflict: "内容已被另一端修改，请刷新后重试",
    device_offline: "电脑离线",
    unknown: "结果未知",
};
export function isCliErrorCode(value) {
    return typeof value === "string" && CLI_ERROR_CODES.includes(value);
}
/** `permissions`: the executor takes CliLaunchOptions.permissions and starts new sessions with full access unless told "ask".
 * `permissionModes`: it also takes each CLI's other permission modes (cliPermissionModes); without it only "full" and "ask". */
export const CLI_FEATURES = ["search", "launchOptions", "attach", "models", "dirs", "permissions", "inboxSteer", "permissionModes", "skills", "gitBranch", "sessionManage", "team", "files", "probe", "conversation", "compact", "regenerate", "dispatchChecks", "forkAt", "accounts", "harnesses", "terminalRecovery", "harnessUpgrade5m", "ossAttach", "claudeSettings", "harnessInstall"];
export function parseCliForkPoint(value) {
    if (!value || typeof value !== "object" || Array.isArray(value))
        return null;
    const { itemId, turnId } = value;
    const valid = (v) => typeof v === "string" && v.length > 0 && v.length <= CLI_LIMITS.itemId;
    if (!valid(itemId) || (turnId !== undefined && !valid(turnId)))
        return null;
    return turnId === undefined ? { itemId } : { itemId, turnId };
}
export function canCompactSession(session, features) {
    return features?.includes("compact") === true && session.online && session.state !== "stopped" && !session.archived && !session.hidden &&
        session.liveIn === "nexbot" && !!session.terminal && (session.engine === "claude" || session.engine === "codex");
}
/** Safe to show in the queue. Never forward raw terminal diagnostics. */
export const CLI_COMPACT_BUSY_HINTS = {
    blocked: "终端有待处理的提示，未执行压缩",
    changed: "终端状态已变化，未执行压缩",
    settling: "终端尚未就绪，未执行压缩",
};
export const CLI_BRANCH_RE = /^[a-zA-Z0-9][a-zA-Z0-9._/-]*$/;
export const CLI_BRANCH_LIMIT = 200;
export function isCliBranchName(value) {
    return (typeof value === "string" &&
        value.length >= 1 &&
        value.length <= 120 &&
        CLI_BRANCH_RE.test(value) &&
        !value.includes("..") &&
        !value.includes("//") &&
        !value.endsWith("/") &&
        !value.endsWith(".") &&
        !value.endsWith(".lock"));
}
/** What the page shows when the computer's executor lacks a feature. */
export const CLI_OUTDATED_TEXT = "电脑端版本过旧，升级后可用";
export function hasCliFeature(capability, feature) {
    return capability?.features?.includes(feature) === true;
}
// ---------------------------------------------------------------------------
// Launch options: model and reasoning effort (Claude Code 2.1 `--model` /
// `--effort`, Codex 0.163 `-m` / `-c model_reasoning_effort=`)
/** Effort levels each CLI accepts. */
export const CLI_EFFORTS = {
    claude: ["low", "medium", "high", "xhigh", "max"],
    codex: ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"],
    zcode: ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"],
    agy: ["low", "medium", "high", "xhigh", "max"],
};
/** Suggestions for the model picker; any name matching CLI_MODEL_RE is accepted. */
export const CLI_MODELS = {
    claude: [
        { id: "fable", label: "Fable" },
        { id: "opus", label: "Opus" },
        { id: "sonnet", label: "Sonnet" },
        { id: "haiku", label: "Haiku" },
    ],
    codex: ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6.1-sol", "gpt-6-astra"].map((id) => ({ id, label: id })),
    zcode: [],
    agy: [],
};
// an alias or full model name (`opus[1m]`, `gpt-6.2-sol`, a gateway's `auto/claude-opus-5-5[1m]`,
// or ZCode's `<providerId>/<modelId>`); it starts alphanumeric so it can never read as a flag,
// and carries nothing a shell or cmd.exe interprets
export const CLI_MODEL_RE = /^[A-Za-z0-9][A-Za-z0-9._:/\-[\]]{0,199}$/;
export const CLI_MODEL_PROVIDER_KINDS = ["plan", "api"];
const ZCODE_ACCOUNT_PROVIDER_INFO = {
    "account:bigmodel-individual-coding-plan": { label: "BigModel", badge: "个人" },
    "account:bigmodel-team-coding-plan": { label: "BigModel", badge: "团队" },
    "account:bigmodel-start-plan": { label: "Start Plan", badge: "免费" },
    "account:bigmodel-offpeak-idle-plan": { label: "BigModel", badge: "闲时" },
    "account:bigmodel-highspeed-card": { label: "BigModel", badge: "高速" },
    "account:zai-individual-coding-plan": { label: "Z.AI", badge: "个人" },
    "account:zai-team-coding-plan": { label: "Z.AI", badge: "团队" },
    "account:zai-start-plan": { label: "Start Plan", badge: "免费" },
    "account:zai-offpeak-idle-plan": { label: "Z.AI", badge: "闲时" },
    "account:zai-highspeed-card": { label: "Z.AI", badge: "高速" },
};
/** Groups provider-scoped models (e.g. ZCode plans & API providers), placing plans before API providers. */
export function cliModelProviderGroups(models) {
    if (!models.some((row) => row.provider?.trim()))
        return [];
    const byId = new Map();
    const order = [];
    for (const row of models) {
        const id = row.provider?.trim() || "__other__";
        let group = byId.get(id);
        if (!group) {
            const label = row.providerLabel?.trim() || row.description?.trim() || (id === "__other__" ? "其他" : id);
            const badge = row.providerBadge?.trim() || undefined;
            const kind = row.providerKind === "plan" ? "plan" : "api";
            group = { id, label, ...(badge ? { badge } : {}), kind, models: [] };
            byId.set(id, group);
            order.push(group);
        }
        group.models.push(row);
    }
    return [...order.filter((g) => g.kind === "plan"), ...order.filter((g) => g.kind !== "plan")];
}
/** Display label for a chosen or running model id, adding the plan/provider name when multiple providers share a label. */
export function cliModelDisplayLabel(models, id) {
    const row = models.find((entry) => entry.id === id);
    if (row) {
        const providerLabel = row.providerLabel?.trim();
        if (providerLabel && row.provider) {
            const key = row.label.trim().toLowerCase();
            const duplicates = models.filter((entry) => entry.provider !== row.provider && entry.label.trim().toLowerCase() === key);
            if (duplicates.length > 0) {
                const sameProviderLabel = duplicates.some((entry) => entry.providerLabel?.trim() === providerLabel);
                const prefix = sameProviderLabel && row.providerBadge ? `${providerLabel} ${row.providerBadge}` : providerLabel;
                return `${prefix} · ${row.label}`;
            }
        }
        return row.label;
    }
    const slash = id.indexOf("/");
    if (slash > 0 && slash < id.length - 1) {
        const known = ZCODE_ACCOUNT_PROVIDER_INFO[id.slice(0, slash)];
        if (known)
            return `${known.label} · ${id.slice(slash + 1)}`;
    }
    return id;
}
export const CLI_REASONING_LEVELS = ["low", "medium", "high", "xhigh", "max"];
export function cliReasoningChoice(value) {
    if (value === "minimal")
        return "low";
    if (value === "ultra")
        return "max";
    return CLI_REASONING_LEVELS.find((level) => level === value) ?? "high";
}
export function cliModelEfforts(engine, models, model) {
    return models.find((row) => row.id === model)?.efforts ?? CLI_EFFORTS[engine];
}
/** Prefer high, then the closest available level (lower on a tie). */
export function resolveCliEffort(engine, offered, preferred = "high") {
    if (offered.includes(preferred))
        return preferred;
    const order = CLI_EFFORTS[engine];
    const at = order.indexOf(order.includes(preferred) ? preferred : "high");
    return order.filter((level) => offered.includes(level)).sort((a, b) => Math.abs(order.indexOf(a) - at) - Math.abs(order.indexOf(b) - at))[0];
}
export const CLI_MODEL_LIMITS = { models: 200, label: 120, description: 200, provider: 120, providerLabel: 120, providerBadge: 32 };
export function isCliModel(value) {
    return typeof value === "string" && CLI_MODEL_RE.test(value);
}
export function isCliEffort(engine, value) {
    return typeof value === "string" && (CLI_EFFORTS[engine] ?? []).includes(value);
}
export const CLI_PERMISSION_MODES = ["full", "ask", "edits", "plan", "auto", "readonly"];
/** The two every executor with `permissions` takes; the rest need `permissionModes`. */
export const CLI_BASIC_PERMISSION_MODES = ["full", "ask"];
/** A CLI's permission modes in the order a menu shows them, the most cautious first. */
export function cliPermissionModes(engine, features = ["permissions", "permissionModes"]) {
    if (!features.includes("permissions"))
        return [];
    const all = engine === "claude" ? ["plan", "ask", "edits", "full"]
        : engine === "codex" ? ["readonly", "ask", "full"]
            : engine === "zcode" ? ["plan", "ask", "edits", "full"]
                : engine === "agy" ? ["ask", "edits", "full"] : ["ask", "full"];
    return features.includes("permissionModes") ? all : all.filter((mode) => CLI_BASIC_PERMISSION_MODES.includes(mode));
}
/** What a permission mode is called for a CLI (Codex's default writes in its workspace without asking). */
export function cliPermissionLabel(engine, mode) {
    if (engine === "codex" && mode === "ask")
        return "默认";
    return { full: "完全访问", ask: "每次询问", edits: "自动接受编辑", plan: "计划模式", auto: "自动审批", readonly: "只读" }[mode];
}
// ---------------------------------------------------------------------------
// Search and attachments
export const CLI_SEARCH = { queryMax: 200, defaultLimit: 50, maxLimit: 100, snippetMax: 120 };
/** Decoded bytes of one attachment. Base64 makes it ~11.2 MB on the device link,
 * whose frames the executor accepts up to CLI_LINK_FRAME_MAX. */
export const CLI_ATTACH_MAX_BYTES = 8 * 1024 * 1024;
export const CLI_HISTORY_IMAGE_MAX = 512 * 1024;
export const CLI_HISTORY_VIDEO_MAX = 25 * 1024 * 1024;
export const HISTORY_IMAGE_LOCATOR = /^history:(\d{1,16}):[0-9a-f]{64}$/;
export const CLI_ATTACH_NAME_MAX = 200;
const ATTACH_BASE64_MAX = Math.ceil(CLI_ATTACH_MAX_BYTES / 3) * 4;
/** The most of one file `file` returns: enough for a prototype's images and scripts,
 * small enough for one device message (base64 is 4/3 of it). */
export const CLI_FILE_MAX_BYTES = 8 * 1024 * 1024;
const FILE_BASE64_MAX = Math.ceil(CLI_FILE_MAX_BYTES / 3) * 4;
/** The largest message the executor takes from Core: one attachment plus its envelope. */
export const CLI_LINK_FRAME_MAX = 12 * 1024 * 1024;
const BASE64_RE = /^[A-Za-z0-9+/]*={0,2}$/;
/** Bytes a base64 string decodes to, or -1 when it is not canonical padded base64. */
export function base64DecodedLength(value) {
    if (value.length % 4 !== 0 || !BASE64_RE.test(value))
        return -1;
    const padding = value.endsWith("==") ? 2 : value.endsWith("=") ? 1 : 0;
    return (value.length / 4) * 3 - padding;
}
// ---------------------------------------------------------------------------
// Operations (plan 4.2 / 4.4)
export const CLI_OPS = [
    "read",
    "watch",
    "unwatch",
    "start",
    "continue",
    "send",
    "compact",
    "steer",
    "interrupt",
    "answer",
    "git",
    "dispatch_checks",
    "search",
    "attach",
    "history_image",
    "models",
    "skills",
    "dirs",
    "branches",
    "archive",
    "delete",
    "file",
    "probe",
    "account_upsert",
    "account_remove",
    "account_set_default",
    "account_probe",
    "auth_start",
    "auth_submit",
    "auth_cancel",
    "stop_session",
    "harness_status",
    "harness_install",
    "harness_upgrade",
];
export function isCliOp(value) {
    return typeof value === "string" && CLI_OPS.includes(value);
}
export const CLAUDE_SETTING_HINT = "未确认 Claude 设置已生效，请检查终端后重试";
export const CLAUDE_SETTING_DRAFT_HINT = "Claude 终端输入框里有未发送的内容，请处理后重试";
export const isClaudeSettingHint = (message) => message === CLAUDE_SETTING_HINT || message === CLAUDE_SETTING_DRAFT_HINT;
export function parseClaudeSettings(value) {
    return guard(() => {
        const o = rec(value);
        if (!Object.keys(o).length || Object.keys(o).some(key => key !== "model" && key !== "effort"))
            fail();
        const { model, effort } = launchOptions(o, "claude");
        if (!model && !effort)
            fail();
        return pick({ model, effort });
    });
}
export function isGitObjectId(value) {
    return typeof value === "string" && /^[a-f0-9]{7,64}$/i.test(value);
}
export const CLI_WORKTREE_NAME_MAX = 60;
export const CLI_NAMED_WORKTREES_LIMIT = 200;
/** Canonical comparison key for worktree & repo paths across separators, long-path prefixes, and case. */
export function normalizeWorktreePathKey(raw) {
    const clean = raw
        .trim()
        .replace(/^\\\\\?\\UNC\\/i, "\\\\")
        .replace(/^\\\\\?\\/, "")
        .replace(/[\\/]+/g, "/");
    if (clean === "/")
        return "/";
    if (/^[a-zA-Z]:\/?$/.test(clean))
        return `${clean[0].toLowerCase()}:/`;
    return clean.replace(/\/+$/, "").toLowerCase();
}
/** Classifies a git worktree path into user-managed local worktrees vs third-party / temp / team tool worktrees. */
export function classifyWorktreePath(rawPath) {
    const key = normalizeWorktreePathKey(rawPath);
    const parts = rawPath.replace(/^\\\\\?\\/, "").split(/[\\/]+/).filter(Boolean);
    const base = parts[parts.length - 1] || rawPath;
    const tail2 = parts.length >= 2 ? `${parts[parts.length - 2]}/${base}` : base;
    if (/\/\.codex\/worktrees\//.test(key))
        return { kind: "tool", tool: "Codex", folder: tail2 };
    if (/\/\.gemini\/antigravity\/worktrees\//.test(key))
        return { kind: "tool", tool: "Gemini", folder: base };
    if (/\/\.claude\/worktrees\//.test(key))
        return { kind: "tool", tool: "Claude", folder: base };
    if (/\/\.zcode\/worktrees\//.test(key))
        return { kind: "tool", tool: "ZCode", folder: tail2 };
    if (/\/appdata\/local\/temp\/|^\/(?:private\/)?tmp\//.test(key))
        return { kind: "tool", tool: "临时", folder: base };
    if (/-team-[a-z0-9]+$/i.test(base) || /\/\.nexbot-worktrees\/.*\/\.nexbot-worktrees\//.test(key)) {
        return { kind: "tool", tool: "协作", folder: base };
    }
    return { kind: "local", folder: base };
}
/** Suggests a concise editable display name when binding an existing worktree. */
export function suggestWorktreeAlias(tree) {
    const { folder } = classifyWorktreePath(tree.path);
    const raw = (tree.branch?.split("/").pop() || folder || "").replace(/[-_]+/g, " ").trim();
    return (raw || folder).slice(0, CLI_WORKTREE_NAME_MAX);
}
/** Default display name for a newly created worktree when the user leaves the name blank. */
export function randomWorktreeName() {
    const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
    const bytes = new Uint8Array(6);
    if (typeof globalThis.crypto?.getRandomValues === "function") {
        globalThis.crypto.getRandomValues(bytes);
    }
    else {
        for (let i = 0; i < bytes.length; i++)
            bytes[i] = Math.floor(Math.random() * 256);
    }
    return `工作树-${Array.from(bytes, (byte) => alphabet[byte % alphabet.length]).join("")}`;
}
export const CLI_OP_TIMEOUT_MS = {
    read: 15_000,
    watch: 5000,
    unwatch: 5000,
    start: 30_000,
    continue: 30_000,
    send: 70_000,
    compact: 300_000,
    steer: 70_000,
    interrupt: 10_000,
    answer: 10_000,
    dispatch_checks: 20_000,
    git: 20_000,
    // the device stops scanning well before this (its own budget is ~8 s)
    search: 10_000,
    history_image: 60_000,
    attach: 60_000,
    // zcode app-server cold-start allows 12 s; agy models cold-start + proxy fallback can take 15+ s
    models: 30_000,
    skills: 15_000,
    dirs: 8000,
    branches: 8000,
    archive: 20_000,
    delete: 20_000,
    file: 30_000,
    // each CLI answers `--version` within 3 s; Windows first reads the PATH from the registry
    probe: 20_000,
    account_upsert: 20_000,
    account_remove: 10_000,
    account_set_default: 10_000,
    account_probe: 30_000,
    auth_start: 20_000,
    auth_submit: 20_000,
    auth_cancel: 10_000,
    stop_session: 15_000,
    harness_status: 20_000,
    harness_install: 300_000,
    harness_upgrade: 300_000,
};
/** Operations that change state: never re-sent after a timeout or a drop.
 * `attach` is not one: each call writes a new uniquely named file and touches no
 * session, and keeping it out keeps the file bytes out of the op record and lets
 * several files of one session upload at once. */
export const CLI_OP_MUTATING = new Set([
    "start",
    "continue",
    "send",
    "compact",
    "steer",
    "interrupt",
    "answer",
    "archive",
    "delete",
    "account_upsert",
    "account_remove",
    "account_set_default",
    "auth_start",
    "auth_submit",
    "auth_cancel",
    "stop_session",
    "harness_install",
    "harness_upgrade",
]);
export const CLI_QUEUE_STATUSES = [
    "pending", "claimed", "sent", "confirmed", "failed", "withdrawn", "uncertain",
];
// ---------------------------------------------------------------------------
// Device -> Core (DCP)
export const CLI_RECONCILE_UNKNOWN_REASONS = ["missing_local_record", "interrupted_local_record", "in_flight"];
// ---------------------------------------------------------------------------
// Helpers
const textEncoder = new TextEncoder();
export function utf8ByteLength(text) {
    return textEncoder.encode(text).length;
}
/** Cuts `text` to at most `maxBytes` of UTF-8 without splitting a code point
 * (a surrogate pair stays whole; a lone surrogate counts as the 3 bytes of
 * U+FFFD, what TextEncoder writes for it). Returns the input when it fits. */
export function truncateUtf8(text, maxBytes) {
    if (!(maxBytes > 0))
        return "";
    const limit = Math.floor(maxBytes);
    // a UTF-16 unit is at most 3 bytes, so a short string always fits
    if (text.length * 3 <= limit)
        return text;
    let bytes = 0;
    let index = 0;
    for (const char of text) {
        const code = char.codePointAt(0) ?? 0;
        const size = code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
        if (bytes + size > limit)
            return text.slice(0, index);
        bytes += size;
        index += char.length;
    }
    return text;
}
/** Clamps a requested terminal size into TERM_LIMITS; a missing or
 * non-numeric value takes the default. */
export function clampTermSize(cols, rows) {
    const pick = (value, fallback, min, max) => {
        if (typeof value !== "number" || !Number.isFinite(value))
            return fallback;
        return Math.min(max, Math.max(min, Math.round(value)));
    };
    return {
        cols: pick(cols, TERM_DEFAULT.cols, TERM_LIMITS.minCols, TERM_LIMITS.maxCols),
        rows: pick(rows, TERM_DEFAULT.rows, TERM_LIMITS.minRows, TERM_LIMITS.maxRows),
    };
}
const SAFE_CLI_ARG_RE = /^[A-Za-z0-9._:/=-]+$/;
/** An argument nex_bot may put on a CLI command line itself. */
export function isSafeCliArg(value) {
    return typeof value === "string" && value.length > 0 && value.length <= 4096 && SAFE_CLI_ARG_RE.test(value);
}
const WINDOWS_DRIVE_RE = /^[A-Za-z]:[\\/]/;
const UNC_RE = /^[\\/]{2}([^\\/?.][^\\/]*)[\\/][^\\/]+/;
/** Syntax only: a Windows drive path, a UNC path or a POSIX absolute path.
 * It touches no file system; the device checks the directory exists. */
export function isAbsoluteCwd(value) {
    if (typeof value !== "string" || value.length === 0 || value.length > CLI_LIMITS.cwd)
        return false;
    if (value.includes("\0"))
        return false;
    if (WINDOWS_DRIVE_RE.test(value))
        return true;
    if (UNC_RE.test(value))
        return true;
    // a leading single slash; `//` and `\\` that are not a share are not paths
    return value.startsWith("/") && !value.startsWith("//");
}
// ---------------------------------------------------------------------------
// Parsing internals. They throw this private error; the public parse*
// functions catch everything and return null.
class Invalid extends Error {
}
function fail() {
    throw new Invalid();
}
function guard(parse) {
    try {
        return parse();
    }
    catch {
        return null;
    }
}
function rec(value) {
    if (typeof value !== "object" || value === null || Array.isArray(value))
        fail();
    return value;
}
function str(value, max, min = 0) {
    if (typeof value !== "string" || value.length > max || value.length < min)
        fail();
    return value;
}
function int(value, min, max) {
    if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max)
        fail();
    return value;
}
function bool(value) {
    if (typeof value !== "boolean")
        fail();
    return value;
}
function oneOf(value, list) {
    if (typeof value !== "string" || !list.includes(value))
        fail();
    return value;
}
function arr(value, max) {
    if (!Array.isArray(value) || value.length > max)
        fail();
    return value;
}
function present(o, key) {
    return Object.hasOwn(o, key) && o[key] !== undefined;
}
function optStr(o, key, max, min = 0) {
    return present(o, key) ? str(o[key], max, min) : undefined;
}
/** Validates an optional idempotency `requestId` on CLI call/result frames; drops invalid or oversized values. */
function optRequestId(o) {
    if (!present(o, "requestId") || typeof o.requestId !== "string")
        return undefined;
    const trimmed = o.requestId.trim();
    return trimmed.length >= 1 && trimmed.length <= CLI_LIMITS.requestId ? trimmed : undefined;
}
function optInt(o, key, min, max) {
    return present(o, key) ? int(o[key], min, max) : undefined;
}
function optBool(o, key) {
    return present(o, key) ? bool(o[key]) : undefined;
}
/** Copies only the keys whose value is not undefined. */
function pick(o) {
    const out = {};
    for (const key of Object.keys(o))
        if (o[key] !== undefined)
            out[key] = o[key];
    return out;
}
const U32_MAX = 0xffff_ffff;
const COUNTER_MAX = Number.MAX_SAFE_INTEGER;
function sid(value) {
    return int(value, 0, U32_MAX);
}
function cols(value) {
    return int(value, TERM_LIMITS.minCols, TERM_LIMITS.maxCols);
}
function rows(value) {
    return int(value, TERM_LIMITS.minRows, TERM_LIMITS.maxRows);
}
function ref(value) {
    const parsed = parseCliRef(value);
    if (!parsed)
        fail();
    return `${parsed.engine}:${parsed.nativeId}`;
}
function key(value) {
    const parsed = parseCliKey(value);
    if (!parsed)
        fail();
    return `${parsed.deviceId}:${parsed.ref}`;
}
function nativeIdOf(value) {
    if (!isCliNativeId(value))
        fail();
    return value;
}
function deviceIdOf(value) {
    if (!isCliDeviceId(value))
        fail();
    return value;
}
// ---------------------------------------------------------------------------
// Parsers: sessions, items, capability
function sessionWire(value) {
    const o = rec(value);
    const lastActivityAt = int(o.lastActivityAt, 0, COUNTER_MAX);
    const engine = oneOf(o.engine, CLI_ENGINES);
    return pick({
        engine,
        effort: isCliEffort(engine, o.effort) ? o.effort : undefined,
        nativeId: nativeIdOf(o.nativeId),
        configDir: str(o.configDir, CLI_LIMITS.configDir),
        cwd: str(o.cwd, CLI_LIMITS.cwd),
        title: str(o.title, CLI_LIMITS.title),
        gitBranch: optStr(o, "gitBranch", CLI_LIMITS.gitBranch),
        state: oneOf(o.state, CLI_SESSION_STATES),
        waitingFor: optStr(o, "waitingFor", CLI_LIMITS.waitingFor),
        liveIn: present(o, "liveIn") ? oneOf(o.liveIn, CLI_LIVE_IN) : undefined,
        terminal: optStr(o, "terminal", CLI_LIMITS.terminal, 1),
        sendVia: present(o, "sendVia") ? oneOf(o.sendVia, CLI_SEND_VIA) : undefined,
        repoRoot: optStr(o, "repoRoot", CLI_LIMITS.cwd, 1),
        forkOf: present(o, "forkOf") ? nativeIdOf(o.forkOf) : undefined,
        sideOf: present(o, "sideOf") ? nativeIdOf(o.sideOf) : undefined,
        model: optStr(o, "model", CLI_LIMITS.model),
        cliVersion: optStr(o, "cliVersion", CLI_LIMITS.cliVersion),
        // a usage this side cannot read is left out rather than dropping the row
        context: present(o, "context") ? guard(() => contextUsage(rec(o.context))) ?? undefined : undefined,
        telemetry: present(o, "telemetry") ? guard(() => sessionTelemetry(rec(o.telemetry))) ?? undefined : undefined,
        createdAt: optInt(o, "createdAt", 0, COUNTER_MAX),
        lastActivityAt,
        archived: optBool(o, "archived") === true ? true : undefined,
        writerUnknown: optBool(o, "writerUnknown"),
        accountId: present(o, "accountId") && isCliAccountId(o.accountId) ? o.accountId : undefined,
    });
}
const TOKENS_MAX = 100_000_000;
function contextUsage(o) {
    const total = o.totalTokens;
    return pick({
        used: int(o.used, 1, TOKENS_MAX),
        window: optInt(o, "window", 1, TOKENS_MAX),
        totalTokens: typeof total === "number" && Number.isSafeInteger(total) && total >= 0 ? total : undefined,
        cacheHitRate: guard(() => optFinite(o, "cacheHitRate", 0, 1)) ?? undefined,
    });
}
function optFinite(o, key, min, max) {
    if (!present(o, key))
        return undefined;
    const v = o[key];
    if (typeof v !== "number" || !Number.isFinite(v) || v < min || v > max)
        fail();
    return v;
}
function sessionTelemetry(o) {
    return pick({
        liveTps: optFinite(o, "liveTps", 0, 1000),
        medianTps: optFinite(o, "medianTps", 0, 1000),
        meanTps: optFinite(o, "meanTps", 0, 1000),
        p99Tps: optFinite(o, "p99Tps", 0, 1000),
        ttftMs: optFinite(o, "ttftMs", 0, 300_000),
        streaming: optBool(o, "streaming"),
        sampleCount: optInt(o, "sampleCount", 0, 1_000_000),
    });
}
function sessionView(value) {
    const o = rec(value);
    const wire = sessionWire(o);
    const deviceId = deviceIdOf(o.deviceId);
    const expected = `${deviceId}:${wire.engine}:${wire.nativeId}`;
    if (o.key !== expected)
        fail();
    const permissions = present(o, "permissions") ? guard(() => oneOf(o.permissions, CLI_PERMISSION_MODES)) ?? undefined : undefined;
    const commands = present(o, "commands") ? skillRows(o.commands) : undefined;
    const createdAt = optInt(o, "createdAt", 0, COUNTER_MAX);
    const sortOrder = optFinite(o, "sortOrder", -1e15, 1e15);
    return pick({ ...wire, key: expected, deviceId, hidden: bool(o.hidden), online: bool(o.online), mobileNotify: optBool(o, "mobileNotify"), createdAt, sortOrder, permissions, commands });
}
function sessionActivity(value) {
    const o = rec(value);
    const rows = (list) => arr(list, 64).map(value => {
        const entry = rec(value);
        return { title: str(entry.title, 200), state: str(entry.state, 32, 1) };
    });
    return { todos: rows(o.todos), agents: rows(o.agents), jobs: rows(o.jobs) };
}
export function parseCliSessionActivity(value) {
    return guard(() => sessionActivity(value));
}
function planRows(value, max) {
    if (value === undefined)
        return [];
    return arr(value, max).map(entry => {
        const row = rec(entry);
        return { title: str(row.title, CLI_PLAN_LIMITS.title, 1), state: oneOf(row.state, CLI_PLAN_STATES) };
    });
}
function turnPlan(value) {
    const o = rec(value);
    return { steps: planRows(o.steps, CLI_PLAN_LIMITS.steps), agents: planRows(o.agents, CLI_PLAN_LIMITS.tasks), jobs: planRows(o.jobs, CLI_PLAN_LIMITS.tasks) };
}
function turnInfo(value) {
    const o = rec(value);
    return pick({
        state: oneOf(o.state, ["running", "ended", "aborted", "failed"]),
        startedAt: int(o.startedAt, 0, COUNTER_MAX),
        endedAt: optInt(o, "endedAt", 0, COUNTER_MAX),
        nativeComplete: optBool(o, "nativeComplete"),
        hasDetails: bool(o.hasDetails),
        revision: str(o.revision, 128, 1),
        preview: optStr(o, "preview", TURN_PREVIEW_MAX),
        activity: optStr(o, "activity", CLI_LIMITS.message),
        provisionalId: optStr(o, "provisionalId", CLI_LIMITS.itemId, 1),
        pages: present(o, "pages") ? arr(o.pages, 20).map(path => str(path, CLI_LIMITS.cwd, 1)) : undefined,
        files: present(o, "files") ? arr(o.files, 20).map(path => str(path, CLI_LIMITS.cwd, 1)) : undefined,
        // A malformed plan drops only the plan, never the item that carries it.
        plan: present(o, "plan") ? guard(() => turnPlan(o.plan)) ?? undefined : undefined,
    });
}
function item(value) {
    const o = rec(value);
    const parsed = itemBody(o);
    if (!present(o, "turnId"))
        return parsed;
    const turnId = str(o.turnId, CLI_LIMITS.itemId, 1);
    return { ...parsed, turnId, ...(present(o, "turnInfo") ? { turnInfo: turnInfo(o.turnInfo) } : {}) };
}
function itemBody(o) {
    const id = str(o.id, CLI_LIMITS.itemId, 1);
    const ts = int(o.ts, 0, COUNTER_MAX);
    const seq = optInt(o, "seq", 0, COUNTER_MAX);
    switch (o.kind) {
        case "user": {
            let images;
            if (present(o, "images")) {
                images = arr(o.images, CLI_LIMITS.images).map((path) => str(path, CLI_LIMITS.imagePath, 1));
            }
            return normalizeCliTaskItem(pick({
                kind: "user",
                id,
                ts,
                seq,
                text: str(o.text, ITEM_TEXT_MAX),
                pasteRanges: parseCliPasteRanges(o.text, o.pasteRanges),
                images,
                queued: optBool(o, "queued"),
                queuedByUser: optBool(o, "queuedByUser"),
            }));
        }
        case "assistant":
            return pick({ kind: "assistant", id, ts, seq, text: str(o.text, ITEM_TEXT_MAX),
                replyPhase: o.replyPhase == null ? undefined : oneOf(o.replyPhase, ["commentary", "final", "artifact"]) });
        case "thinking":
            return pick({ kind: "thinking", id, ts, seq, text: str(o.text, SUMMARY_MAX) });
        case "tool":
            return pick({
                kind: "tool",
                id,
                ts,
                seq,
                name: str(o.name, CLI_LIMITS.toolName),
                input: str(o.input, SUMMARY_MAX),
                status: oneOf(o.status, ["running", "ok", "error"]),
                output: optStr(o, "output", TOOL_OUTPUT_MAX),
                // a malformed edit list drops only the diff, never the item
                edits: present(o, "edits") ? guard(() => parseToolEdits(o.edits)) ?? undefined : undefined,
            });
        case "notice": {
            const info = present(o, "taskEnd") ? guard(() => rec(o.taskEnd)) : undefined;
            const taskEnd = info && cliTaskEnd(info.id, info.state);
            return normalizeCliTaskItem(pick({
                kind: "notice",
                id,
                ts,
                seq,
                level: oneOf(o.level, ["info", "error"]),
                text: str(o.text, CLI_LIMITS.noticeText),
                taskEnd: taskEnd ?? undefined,
            }));
        }
        case "turn":
            return pick({ kind: "turn", id, ts, seq, phase: oneOf(o.phase, ["started", "ended", "aborted"]) });
        default:
            return fail();
    }
}
function items(value) {
    return arr(value, MAX_ITEMS_PER_MESSAGE).map(item);
}
function capability(value) {
    const o = rec(value);
    if (o.version !== CLI_AGENTS_PROTOCOL_VERSION)
        fail();
    const engines = [];
    for (const engine of arr(o.engines, CLI_ENGINES.length * 2)) {
        const parsed = oneOf(engine, CLI_ENGINES);
        if (!engines.includes(parsed))
            engines.push(parsed);
    }
    const t = rec(o.terminal);
    if (t.name !== "herdr-core")
        fail();
    const terminal = pick({
        name: "herdr-core",
        version: str(t.version, 64, 1),
        ready: bool(t.ready),
        error: optStr(t, "error", CLI_LIMITS.message),
    });
    let forkEngines;
    if (present(o, "forkEngines")) {
        forkEngines = [];
        for (const engine of arr(o.forkEngines, CLI_ENGINES.length * 2)) {
            const parsed = oneOf(engine, CLI_ENGINES);
            if (!forkEngines.includes(parsed))
                forkEngines.push(parsed);
        }
    }
    // a newer executor may list features this side does not know yet: those are
    // dropped instead of failing the whole capability (and with it the device)
    let features;
    if (present(o, "features")) {
        features = [];
        for (const entry of arr(o.features, 32)) {
            const name = str(entry, 64);
            if (CLI_FEATURES.includes(name) && !features.includes(name))
                features.push(name);
        }
    }
    const agyNeedsUpdate = optBool(o, "agyNeedsUpdate");
    return { version: 1, engines, terminal, ...(o.turnLedger === 1 ? { turnLedger: 1 } : {}), ...(forkEngines ? { forkEngines } : {}), ...(features ? { features } : {}), ...(agyNeedsUpdate ? { agyNeedsUpdate } : {}) };
}
function deviceView(value) {
    const o = rec(value);
    const accounts = present(o, "accounts") ? (parseCliAccountViews(o.accounts) ?? undefined) : undefined;
    return pick({
        id: deviceIdOf(o.id),
        name: str(o.name, CLI_LIMITS.deviceName),
        online: bool(o.online),
        ...(present(o, "wakeable") ? { wakeable: bool(o.wakeable) } : {}),
        cliAgents: o.cliAgents === null ? null : capability(o.cliAgents),
        accounts,
    });
}
function cliError(value) {
    const o = rec(value);
    return pick({ code: oneOf(o.code, CLI_ERROR_CODES), message: optStr(o, "message", CLI_LIMITS.message) });
}
export function parseCliSessionWire(value) {
    return guard(() => sessionWire(value));
}
export function parseCliSessionView(value) {
    return guard(() => sessionView(value));
}
export function parseCliItem(value) {
    return guard(() => item(value));
}
/** At most MAX_ITEMS_PER_MESSAGE items; one invalid item rejects the list. */
export function parseCliItems(value) {
    return guard(() => items(value));
}
export function parseCliAgentsCapability(value) {
    return guard(() => capability(value));
}
export function parseCliDeviceView(value) {
    return guard(() => deviceView(value));
}
// ---------------------------------------------------------------------------
// Parsers: workbench sessions and the outbox queue
function workbenchSession(value) {
    const o = rec(value);
    return pick({
        id: str(o.id, 128, 1),
        sessionKey: present(o, "sessionKey") && o.sessionKey !== null ? key(o.sessionKey) : null,
        deviceId: present(o, "deviceId") && o.deviceId !== null ? deviceIdOf(o.deviceId) : null,
        engine: present(o, "engine") && o.engine !== null ? oneOf(o.engine, CLI_ENGINES) : null,
        cwd: str(o.cwd, CLI_LIMITS.cwd),
        parentId: present(o, "parentId") && o.parentId !== null ? str(o.parentId, 128, 1) : null,
        kind: oneOf(o.kind, ["main", "fork", "side", "worker"]),
        title: str(o.title, CLI_LIMITS.title),
        archived: bool(o.archived),
        deleted: bool(o.deleted),
        version: int(o.version, 0, COUNTER_MAX),
        createdAt: int(o.createdAt, 0, COUNTER_MAX),
        updatedAt: int(o.updatedAt, 0, COUNTER_MAX),
        activeAccountId: present(o, "activeAccountId") && isCliAccountId(o.activeAccountId) ? o.activeAccountId : undefined,
        segmentCount: optInt(o, "segmentCount", 1, 10_000),
        hasPendingHandoff: optBool(o, "hasPendingHandoff") === true ? true : undefined,
    });
}
function queueEntry(value) {
    const o = rec(value);
    return pick({
        id: str(o.id, 128, 1),
        seq: int(o.seq, 0, COUNTER_MAX),
        text: str(o.text, MAX_SEND_TEXT),
        pasteRanges: parseCliPasteRanges(o.text, o.pasteRanges),
        clientMessageId: optStr(o, "clientMessageId", 128, 1),
        delivery: present(o, "delivery") ? oneOf(o.delivery, CLI_DELIVERY_ACTIONS) : undefined,
        command: present(o, "command") ? oneOf(o.command, ["compact"]) : undefined,
        status: oneOf(o.status, CLI_QUEUE_STATUSES),
        version: int(o.version, 0, COUNTER_MAX),
        createdAt: int(o.createdAt, 0, COUNTER_MAX),
        updatedAt: int(o.updatedAt, 0, COUNTER_MAX),
        revisesMessageId: optStr(o, "revisesMessageId", CLI_LIMITS.itemId, 1),
        errorCode: present(o, "errorCode") ? oneOf(o.errorCode, CLI_ERROR_CODES) : undefined,
        errorMessage: optStr(o, "errorMessage", CLI_LIMITS.message, 1),
    });
}
function queueView(value) {
    const o = rec(value);
    return pick({
        workbenchId: str(o.workbenchId, 128, 1),
        sessionKey: key(o.sessionKey),
        paused: bool(o.paused),
        pauseReason: optStr(o, "pauseReason", 40, 1),
        entries: arr(o.entries, 200).map(queueEntry),
    });
}
export function parseCliWorkbenchSession(value) {
    return guard(() => workbenchSession(value));
}
export function parseCliQueueView(value) {
    return guard(() => queueView(value));
}
// ---------------------------------------------------------------------------
// Parsers: operations
const CLI_ANSWER_DECISIONS = ["allow", "deny"];
function answersMap(value) {
    const o = rec(value);
    const keys = Object.keys(o);
    if (keys.length > CLI_LIMITS.requestQuestions)
        fail();
    const out = {};
    for (const k of keys) {
        if (k === "__proto__" || k.length > CLI_LIMITS.requestQuestion)
            fail();
        out[k] = str(o[k], CLI_LIMITS.requestAnswer);
    }
    return out;
}
function requestQuestions(value) {
    return arr(value, CLI_LIMITS.requestQuestions).map((entry) => {
        const q = rec(entry);
        return pick({
            question: str(q.question, CLI_LIMITS.requestQuestion),
            header: optStr(q, "header", CLI_LIMITS.requestOption),
            options: arr(q.options, CLI_LIMITS.requestOptions).map((opt) => {
                const p = rec(opt);
                return pick({
                    label: str(p.label, CLI_LIMITS.requestOption),
                    description: optStr(p, "description", CLI_LIMITS.requestDescription),
                });
            }),
            multiSelect: optBool(q, "multiSelect"),
            optional: optBool(q, "optional") === true ? true : undefined,
            allowOther: optBool(q, "allowOther") === false ? false : undefined,
        });
    });
}
function requestOptions(value) {
    return arr(value, CLI_LIMITS.requestOptions).map((entry) => str(entry, CLI_LIMITS.requestOption));
}
function requestFields(o) {
    let secret;
    if (present(o, "secret")) {
        const parsed = parseSecretCardView(o.secret);
        if (!parsed)
            fail();
        secret = parsed;
    }
    return {
        id: str(o.id, CLI_LIMITS.requestId, 1),
        kind: oneOf(o.kind, CLI_REQUEST_KINDS),
        tool: str(o.tool, CLI_LIMITS.requestTool),
        summary: str(o.summary, SUMMARY_MAX),
        detail: optStr(o, "detail", CLI_LIMITS.requestDetail),
        options: present(o, "options") ? requestOptions(o.options) : undefined,
        questions: present(o, "questions") ? requestQuestions(o.questions) : undefined,
        always: optBool(o, "always") === true ? true : undefined,
        secret,
        expiresAt: int(o.expiresAt, 0, COUNTER_MAX),
    };
}
function requestView(value) {
    const o = rec(value);
    const fields = requestFields(o);
    return pick({
        id: fields.id,
        key: key(o.key),
        kind: fields.kind,
        tool: fields.tool,
        summary: fields.summary,
        reviewReason: optStr(o, "reviewReason", 500),
        mobileTitle: optStr(o, "mobileTitle", 120),
        mobileSubtitle: optStr(o, "mobileSubtitle", 64),
        mobilePreview: optStr(o, "mobilePreview", 280),
        detail: fields.detail,
        options: fields.options,
        questions: fields.questions,
        always: fields.always,
        secret: fields.secret,
        createdAt: int(o.createdAt, 0, COUNTER_MAX),
        expiresAt: fields.expiresAt,
    });
}
export function parseCliRequestView(value) {
    return guard(() => requestView(value));
}
function attentionDispatch(value) {
    const o = rec(value);
    return pick({
        id: str(o.id, 128, 1),
        botId: str(o.botId, 128, 1),
        title: str(o.title, CLI_LIMITS.title),
        status: oneOf(o.status, CLI_ATTENTION_DISPATCH_STATUSES),
        reworkCount: int(o.reworkCount, 0, 100),
        question: optStr(o, "question", CLI_LIMITS.requestQuestion),
        doneWhen: arr(o.doneWhen, 20).map((entry) => str(entry, 500)),
    });
}
function attentionView(value) {
    const o = rec(value);
    const phase = oneOf(o.phase, CLI_ATTENTION_PHASES);
    const error = optStr(o, "error", CLI_LIMITS.turnError);
    if (error !== undefined && phase !== "error")
        fail();
    return pick({
        key: key(o.key),
        phase,
        rank: int(o.rank, 0, 1000),
        counted: bool(o.counted),
        since: int(o.since, 0, COUNTER_MAX),
        pendingResult: optBool(o, "pendingResult"),
        mobilePendingResult: optBool(o, "mobilePendingResult"),
        mobileTitle: optStr(o, "mobileTitle", 120),
        mobileSubtitle: optStr(o, "mobileSubtitle", 64),
        mobilePreview: optStr(o, "mobilePreview", 280),
        mobileTeam: present(o, "mobileTeam") ? { total: int(rec(o.mobileTeam).total, 1, 1000), done: int(rec(o.mobileTeam).done, 0, 1000) } : undefined,
        mobileSilent: optBool(o, "mobileSilent"),
        workerCards: present(o, "workerCards") ? arr(o.workerCards, MAX_SESSIONS).map(value => {
            const card = rec(value);
            return { id: str(card.id, CLI_LIMITS.requestId, 1), preview: str(card.preview, 280, 1) };
        }) : undefined,
        dispatch: present(o, "dispatch") ? attentionDispatch(o.dispatch) : undefined,
        error,
    });
}
/** `model` and `effort` of a start or continue; an effort the engine does not
 * have is invalid rather than dropped, so the user never gets a silent default. */
function launchOptions(o, engine) {
    const out = {};
    if (present(o, "model")) {
        if (!isCliModel(o.model))
            fail();
        out.model = o.model;
    }
    if (present(o, "effort")) {
        if (!isCliEffort(engine, o.effort))
            fail();
        out.effort = o.effort;
    }
    if (present(o, "permissions"))
        out.permissions = oneOf(o.permissions, CLI_PERMISSION_MODES);
    return out;
}
const ARGS_PARSERS = {
    read: (o) => {
        const view = present(o, "view") ? oneOf(o.view, ["conversation", "detail"]) : undefined;
        if (o.activity === true && (view || present(o, "before") || present(o, "turnId")))
            fail();
        return pick({
            ref: ref(o.ref),
            activity: o.activity === true ? true : undefined,
            before: optStr(o, "before", CLI_LIMITS.itemId, 1),
            limit: optInt(o, "limit", 1, MAX_ITEMS_PER_MESSAGE),
            epochFloor: optInt(o, "epochFloor", 1, COUNTER_MAX),
            view,
            turnId: view === "detail" ? str(o.turnId, CLI_LIMITS.itemId, 1) : undefined,
        });
    },
    watch: (o) => pick({
        ref: ref(o.ref), epochFloor: optInt(o, "epochFloor", 1, COUNTER_MAX),
        view: present(o, "view") ? oneOf(o.view, ["conversation", "both"]) : undefined,
    }),
    unwatch: (o) => ({ ref: ref(o.ref) }),
    start: (o) => {
        const cwd = o.cwd;
        if (!isAbsoluteCwd(cwd))
            fail();
        let worktree;
        if (present(o, "worktree")) {
            const tree = rec(o.worktree);
            const branch = str(tree.branch, 120, 1);
            if (!isCliBranchName(branch))
                fail();
            let baseBranch;
            if (present(tree, "baseBranch")) {
                const base = str(tree.baseBranch, 120, 1);
                if (!isCliBranchName(base))
                    fail();
                baseBranch = base;
            }
            worktree = pick({ branch, requestId: str(tree.requestId, 128, 1), baseBranch });
        }
        let branch;
        if (present(o, "branch")) {
            const target = str(o.branch, 120, 1);
            if (!isCliBranchName(target))
                fail();
            branch = target;
        }
        const engine = oneOf(o.engine, CLI_ENGINES);
        let forkFrom;
        if (present(o, "forkFrom")) {
            forkFrom = ref(o.forkFrom);
            // a fork resumes a session of the engine being started, never another one
            if (!forkFrom.startsWith(`${engine}:`))
                fail();
        }
        let forkAt;
        if (present(o, "forkAt")) {
            const point = parseCliForkPoint(o.forkAt);
            if (!point || !forkFrom)
                fail();
            forkAt = point;
        }
        const branchDirty = present(o, "branchDirty") ? oneOf(o.branchDirty, ["discard", "keep"]) : undefined;
        const branchCreate = present(o, "branchCreate") ? bool(o.branchCreate) || undefined : undefined;
        const createDir = present(o, "createDir") ? bool(o.createDir) || undefined : undefined;
        if (branch && (worktree || forkFrom || createDir))
            fail();
        if ((branchDirty || branchCreate) && !branch)
            fail();
        let team;
        if (present(o, "team")) {
            const parsed = parseTeamStartMeta(o.team);
            if (!parsed || forkFrom)
                fail();
            team = parsed;
        }
        return pick({
            engine,
            cwd,
            cols: present(o, "cols") ? cols(o.cols) : undefined,
            rows: present(o, "rows") ? rows(o.rows) : undefined,
            worktree,
            branch,
            branchDirty,
            branchCreate,
            forkFrom,
            forkAt,
            createDir,
            team,
            accountId: present(o, "accountId") ? (isCliAccountId(o.accountId) ? o.accountId : fail()) : undefined,
            handoffContext: optStr(o, "handoffContext", CLI_ACCOUNT_LIMITS.handoffContext, 1),
            ...launchOptions(o, engine),
        });
    },
    continue: (o) => {
        const target = ref(o.ref);
        return pick({
            ref: target,
            cols: present(o, "cols") ? cols(o.cols) : undefined,
            rows: present(o, "rows") ? rows(o.rows) : undefined,
            accountId: present(o, "accountId") ? (isCliAccountId(o.accountId) ? o.accountId : fail()) : undefined,
            ...launchOptions(o, target.slice(0, target.indexOf(":"))),
        });
    },
    search: (o) => {
        const query = str(o.query, CLI_SEARCH.queryMax, 1);
        if (!query.trim())
            fail();
        return pick({ query, limit: optInt(o, "limit", 1, CLI_SEARCH.maxLimit) });
    },
    models: (o) => pick({
        engine: oneOf(o.engine, CLI_ENGINES),
        accountId: present(o, "accountId") ? (isCliAccountId(o.accountId) ? o.accountId : fail()) : undefined,
    }),
    skills: (o) => {
        const engine = oneOf(o.engine, CLI_ENGINES);
        const cwd = str(o.cwd, CLI_LIMITS.cwd);
        const target = present(o, "ref") ? ref(o.ref) : undefined;
        if ((cwd && !isAbsoluteCwd(cwd)) || (target && !target.startsWith(engine + ":")))
            fail();
        return pick({ engine, cwd, ref: target });
    },
    dirs: (o) => {
        const path = str(o.path, CLI_LIMITS.cwd);
        if (path && !isAbsoluteCwd(path))
            fail();
        return { path };
    },
    branches: (o) => {
        const cwd = o.cwd;
        if (!isAbsoluteCwd(cwd))
            fail();
        return { cwd };
    },
    archive: (o) => ({ ref: ref(o.ref), archived: bool(o.archived) }),
    delete: (o) => ({ ref: ref(o.ref) }),
    file: (o) => {
        const path = str(o.path, CLI_LIMITS.cwd, 1);
        const root = optStr(o, "root", CLI_LIMITS.cwd, 1);
        if (path.includes("\0") || (root !== undefined && !isAbsoluteCwd(root)))
            fail();
        return pick({ ref: ref(o.ref), path, root, maxBytes: int(o.maxBytes, 1, CLI_FILE_MAX_BYTES) });
    },
    probe: () => ({}),
    account_upsert: (o) => parseCliAccountUpsertInput(o) ?? fail(),
    account_remove: (o) => ({ id: isCliAccountId(o.id) ? o.id : fail() }),
    account_set_default: (o) => ({ id: isCliAccountId(o.id) ? o.id : fail() }),
    account_probe: (o) => pick({
        id: present(o, "id") ? (isCliAccountId(o.id) ? o.id : fail()) : undefined,
        includeQuota: optBool(o, "includeQuota"),
    }),
    auth_start: (o) => parseCliAuthStartInput(o) ?? fail(),
    auth_submit: (o) => parseCliAuthSubmitInput(o) ?? fail(),
    auth_cancel: (o) => ({ flowId: str(o.flowId, CLI_ACCOUNT_LIMITS.flowId, 1) }),
    stop_session: (o) => pick({ ref: ref(o.ref), force: optBool(o, "force") }),
    harness_status: (o) => pick({ refresh: optBool(o, "refresh") }),
    harness_install: (o) => ({ engine: oneOf(o.engine, CLI_ENGINES) }),
    harness_upgrade: (o) => ({ engine: oneOf(o.engine, CLI_ENGINES) }),
    history_image: (o) => {
        const locator = str(o.locator, 90);
        if (!HISTORY_IMAGE_LOCATOR.test(locator))
            fail();
        return { ref: ref(o.ref), itemId: str(o.itemId, CLI_LIMITS.itemId, 1), locator };
    },
    attach: (o) => {
        const name = str(o.name, CLI_ATTACH_NAME_MAX, 1);
        if (present(o, "download")) {
            const download = parseCliOssDownload(o.download, CLI_ATTACH_MAX_BYTES);
            if (!download || present(o, "data"))
                fail();
            return { ref: ref(o.ref), name, download };
        }
        const data = str(o.data, ATTACH_BASE64_MAX);
        if (base64DecodedLength(data) < 0)
            fail();
        return { ref: ref(o.ref), name, data };
    },
    send: (o) => {
        const text = str(o.text, MAX_SEND_TEXT, 1);
        if (utf8ByteLength(text) > MAX_SEND_TEXT)
            fail();
        const target = ref(o.ref);
        const claudeSettings = present(o, "claudeSettings") ? parseClaudeSettings(o.claudeSettings) : undefined;
        if (claudeSettings === null || (claudeSettings && (!target.startsWith("claude:") || present(o, "regenerateFrom"))))
            fail();
        return pick({ ref: target, text, clientMessageId: optStr(o, "clientMessageId", 128, 1), claudeSettings, regenerateFrom: optStr(o, "regenerateFrom", CLI_LIMITS.itemId, 1),
            recoverTerminal: optStr(o, "recoverTerminal", CLI_LIMITS.terminal, 1) });
    },
    compact: (o) => {
        const session = ref(o.ref);
        if (!session.startsWith("claude:") && !session.startsWith("codex:"))
            fail();
        const instructions = optStr(o, "instructions", 4096, 1);
        if (instructions && (!session.startsWith("claude:") || /[\p{Cc}\p{Zl}\p{Zp}]/u.test(instructions)))
            fail();
        return pick({ ref: session, requestedAt: int(o.requestedAt, 1, COUNTER_MAX), instructions });
    },
    steer: (o) => {
        const text = str(o.text, MAX_SEND_TEXT, 1);
        if (utf8ByteLength(text) > MAX_SEND_TEXT)
            fail();
        return { ref: ref(o.ref), text };
    },
    interrupt: (o) => ({ ref: ref(o.ref) }),
    dispatch_checks: (o) => {
        const items = arr(o.items, DISPATCH_DONE_WHEN_MAX);
        if (!items.length || Object.keys(o).some((key) => key !== "ref" && key !== "items"))
            fail();
        return { ref: ref(o.ref), items: items.map((item) => {
                if (typeof item !== "string" || !isDispatchCheckItem(item))
                    fail();
                return item;
            }) };
    },
    git: (o) => {
        const action = oneOf(o.action, ["info", "worktree"]);
        if (action === "info") {
            const base = optStr(o, "base", 64, 7);
            if (base !== undefined && !isGitObjectId(base))
                fail();
            return pick({ ref: ref(o.ref), action, base });
        }
        const branch = str(o.branch, 120, 1);
        if (!/^[a-zA-Z0-9][a-zA-Z0-9._/-]*$/.test(branch))
            fail();
        return { ref: ref(o.ref), action, branch, requestId: str(o.requestId, 128, 1) };
    },
    answer: (o) => pick({
        id: str(o.id, CLI_LIMITS.requestId, 1),
        decision: oneOf(o.decision, CLI_ANSWER_DECISIONS),
        answers: present(o, "answers") ? answersMap(o.answers) : undefined,
        message: optStr(o, "message", CLI_LIMITS.answerMessage),
        always: optBool(o, "always") === true ? true : undefined,
    }),
};
const RESULT_PARSERS = {
    read: (o) => pick({
        items: items(o.items), more: bool(o.more), epoch: optInt(o, "epoch", 1, COUNTER_MAX),
        view: present(o, "view") ? oneOf(o.view, ["conversation", "detail"]) : undefined,
        activity: present(o, "activity") ? sessionActivity(o.activity) : undefined,
    }),
    watch: () => ({}),
    unwatch: () => ({}),
    start: (o) => {
        const session = ref(o.ref);
        const protocol = session.startsWith("agy:") || session.startsWith("zcode:");
        return pick({
            ref: session,
            terminal: protocol ? optStr(o, "terminal", CLI_LIMITS.terminal, 1) : str(o.terminal, CLI_LIMITS.terminal, 1),
            cwd: optStr(o, "cwd", CLI_LIMITS.cwd, 1),
        });
    },
    continue: (o) => {
        const session = ref(o.ref);
        const protocol = session.startsWith("agy:") || session.startsWith("zcode:");
        return pick({
            ref: session,
            terminal: protocol ? optStr(o, "terminal", CLI_LIMITS.terminal, 1) : str(o.terminal, CLI_LIMITS.terminal, 1),
        });
    },
    send: (o) => pick({
        turn: int(o.turn, 0, COUNTER_MAX),
        started: bool(o.started),
        delivery: present(o, "delivery") ? oneOf(o.delivery, CLI_DELIVERY) : undefined,
        waiting: optBool(o, "waiting"),
        nativeQueued: optBool(o, "nativeQueued"),
        held: optBool(o, "held"),
    }),
    compact: (o) => ({ skipped: bool(o.skipped) }),
    steer: (o) => pick({ accepted: bool(o.accepted), started: optBool(o, "started"), delivery: present(o, "delivery") ? oneOf(o.delivery, CLI_DELIVERY) : undefined }),
    interrupt: (o) => ({ outcome: str(o.outcome, CLI_LIMITS.reason) }),
    // a device that answers with an empty result still counts as delivered
    answer: (o) => ({ outcome: present(o, "outcome") ? str(o.outcome, CLI_LIMITS.reason) : "ok" }),
    dispatch_checks: (o) => ({
        checks: arr(o.checks, DISPATCH_DONE_WHEN_MAX).map((raw) => {
            const { item, ok, detail } = rec(raw);
            if (typeof item !== "string" || !isDispatchCheckItem(item) || (ok !== null && typeof ok !== "boolean")
                || typeof detail !== "string" || detail.length > CLI_LIMITS.reason || (!ok && !detail.trim())
                || /[\p{Cc}\p{Zl}\p{Zp}]/u.test(detail))
                fail();
            return { item, ok, detail };
        }),
    }),
    git: (o) => {
        const source = oneOf(o.source, ["worktree", "folder", "none", "failed"]);
        const files = present(o, "files") ? arr(o.files, 500).map((entry) => str(entry, 1024, 1)) : undefined;
        const committed = present(o, "committed") ? rec(o.committed) : undefined;
        return pick({
            source,
            project: optStr(o, "project", CLI_LIMITS.cwd, 1),
            worktree: optStr(o, "worktree", CLI_LIMITS.cwd, 1),
            worktreeName: optStr(o, "worktreeName", CLI_WORKTREE_NAME_MAX, 1),
            branch: optStr(o, "branch", CLI_LIMITS.gitBranch, 1),
            head: optStr(o, "head", 64, 1),
            files,
            fileCount: optInt(o, "fileCount", 0, 4_194_304),
            untracked: optInt(o, "untracked", 0, 4_194_304),
            incomplete: optBool(o, "incomplete"),
            committed: committed && {
                files: int(committed.files, 0, 4_194_304),
                added: int(committed.added, 0, 1_000_000),
                removed: int(committed.removed, 0, 1_000_000),
            },
            added: optInt(o, "added", 0, 1_000_000),
            removed: optInt(o, "removed", 0, 1_000_000),
            error: optStr(o, "error", CLI_LIMITS.message, 1),
        });
    },
    search: (o) => ({
        hits: arr(o.hits, CLI_SEARCH.maxLimit).map((entry) => {
            const hit = rec(entry);
            return { ref: ref(hit.ref), snippet: str(hit.snippet, CLI_SEARCH.snippetMax * 2) };
        }),
    }),
    history_image: (o) => {
        const data = str(o.data, Math.ceil(CLI_HISTORY_VIDEO_MAX / 3) * 4, 1);
        const size = base64DecodedLength(data);
        if (size < 1 || size > CLI_HISTORY_VIDEO_MAX)
            fail();
        return { data };
    },
    attach: (o) => {
        const path = str(o.path, CLI_LIMITS.imagePath, 1);
        if (!isAbsoluteCwd(path))
            fail();
        return { path };
    },
    models: (o) => modelCatalog(o),
    skills: (o) => skillCatalog(o),
    dirs: (o) => dirListing(o),
    branches: (o) => gitBranches(o),
    archive: () => ({}),
    delete: () => ({}),
    file: (o) => {
        const path = str(o.path, CLI_LIMITS.cwd, 1);
        const data = str(o.data, FILE_BASE64_MAX);
        if (!isAbsoluteCwd(path) || base64DecodedLength(data) < 0)
            fail();
        return { path, size: int(o.size, 0, Number.MAX_SAFE_INTEGER), mtime: int(o.mtime, 0, Number.MAX_SAFE_INTEGER), data, truncated: bool(o.truncated) };
    },
    probe: (o) => ({ capability: capability(o.capability) }),
    account_upsert: (o) => ({ account: parseCliAccountView(o.account) ?? fail() }),
    account_remove: () => ({ ok: true }),
    account_set_default: () => ({ ok: true }),
    account_probe: (o) => ({ accounts: parseCliAccountViews(o.accounts) ?? fail() }),
    auth_start: (o) => ({ flow: parseCliAuthFlowView(o.flow) ?? fail() }),
    auth_submit: (o) => ({ flow: parseCliAuthFlowView(o.flow) ?? fail() }),
    auth_cancel: () => ({ ok: true }),
    stop_session: (o) => ({ stopped: bool(o.stopped) }),
    harness_status: (o) => pick({ harnesses: harnessStatusList(o.harnesses), capability: present(o, "capability") ? capability(o.capability) : undefined }),
    harness_install: (o) => ({ harness: harnessStatusRow(o.harness), capability: capability(o.capability) }),
    harness_upgrade: (o) => harnessUpgradeResult(o),
};
function harnessStatusRow(value) {
    const row = rec(value);
    return pick({
        engine: oneOf(row.engine, CLI_ENGINES),
        installed: bool(row.installed),
        version: optStr(row, "version", 128),
        canInstall: optBool(row, "canInstall"),
        canUpgrade: bool(row.canUpgrade),
        updateAvailable: optBool(row, "updateAvailable"),
        running: int(row.running, 0, MAX_SESSIONS),
    });
}
function harnessStatusList(value) {
    return arr(value, CLI_ENGINES.length).map(harnessStatusRow);
}
function harnessUpgradeResult(o) {
    return pick({
        engine: oneOf(o.engine, CLI_ENGINES),
        ok: bool(o.ok),
        upgraded: bool(o.upgraded),
        current: optBool(o, "current"),
        previousVersion: optStr(o, "previousVersion", 128),
        version: optStr(o, "version", 128),
        error: optStr(o, "error", 512),
        output: optStr(o, "output", 8192),
    });
}
export function parseCliHarnessStatus(value) {
    return guard(() => harnessStatusRow(value));
}
export function parseCliHarnessStatuses(value) {
    return guard(() => harnessStatusList(value));
}
export function parseCliHarnessUpgradeResult(value) {
    return guard(() => harnessUpgradeResult(rec(value)));
}
export const SKILL_LIMIT = 512;
export const skillCommandName = /^[\p{L}\p{N}_][\p{L}\p{N}_.:-]{0,127}$/u;
function skillRows(value) {
    return arr(value, SKILL_LIMIT).map(item => {
        const row = rec(item), name = str(row.name, 128, 1);
        if (!skillCommandName.test(name))
            fail();
        return { name, description: str(row.description, 300) };
    });
}
function skillCatalog(o) {
    return { skills: skillRows(o.skills), ...(present(o, "commands") && { commands: skillRows(o.commands) }) };
}
export function parseSkillCatalog(value) {
    return guard(() => skillCatalog(rec(value)));
}
export const CLI_DIR_LIMIT = 500;
export function parseCliDirListing(value) {
    return guard(() => dirListing(rec(value)));
}
function namedWorktree(value) {
    const o = rec(value);
    const repoRoot = o.repoRoot;
    const path = o.path;
    if (!isAbsoluteCwd(repoRoot) || !isAbsoluteCwd(path))
        fail();
    const name = str(o.name, CLI_WORKTREE_NAME_MAX, 1).trim();
    if (!name)
        fail();
    return pick({
        id: str(o.id, 128, 1),
        deviceId: deviceIdOf(o.deviceId),
        repoRoot,
        path,
        name,
        branch: optStr(o, "branch", CLI_LIMITS.gitBranch, 1),
        stale: o.stale === true ? true : undefined,
        lastUsedAt: optInt(o, "lastUsedAt", 0, COUNTER_MAX),
        createdAt: int(o.createdAt, 0, COUNTER_MAX),
        updatedAt: int(o.updatedAt, 0, COUNTER_MAX),
    });
}
export function parseCliNamedWorktree(value) {
    return guard(() => namedWorktree(value));
}
export function parseCliNamedWorktrees(value) {
    return guard(() => arr(value, CLI_NAMED_WORKTREES_LIMIT).map(namedWorktree));
}
export function parseCliGitBranches(value) {
    return guard(() => gitBranches(rec(value)));
}
function gitBranches(o) {
    const git = bool(o.git);
    const branches = [];
    const seen = new Set();
    for (const entry of arr(o.branches, CLI_BRANCH_LIMIT)) {
        if (typeof entry !== "string" || !isCliBranchName(entry) || seen.has(entry))
            continue;
        seen.add(entry);
        branches.push(entry);
    }
    const current = present(o, "current") && isCliBranchName(o.current) ? o.current : undefined;
    const worktrees = Array.isArray(o.worktrees) ? arr(o.worktrees, CLI_BRANCH_LIMIT).flatMap((entry) => {
        const tree = rec(entry);
        return isAbsoluteCwd(tree.path) ? [pick({ path: tree.path, branch: optStr(tree, "branch", CLI_LIMITS.gitBranch, 1) })] : [];
    }) : undefined;
    const repoRoot = present(o, "repoRoot") && isAbsoluteCwd(o.repoRoot) ? o.repoRoot : undefined;
    const namedWorktrees = Array.isArray(o.namedWorktrees)
        ? arr(o.namedWorktrees, CLI_NAMED_WORKTREES_LIMIT).flatMap((entry) => {
            const parsed = parseCliNamedWorktree(entry);
            return parsed ? [parsed] : [];
        })
        : undefined;
    return pick({
        git,
        current,
        dirty: o.dirty === true ? true : undefined,
        branches,
        worktrees,
        repoRoot,
        namedWorktrees,
    });
}
function dirListing(o) {
    const path = str(o.path, CLI_LIMITS.cwd);
    const entries = [];
    for (const entry of arr(o.entries, CLI_DIR_LIMIT)) {
        const row = rec(entry);
        const childPath = str(row.path, CLI_LIMITS.cwd, 1);
        if (!isAbsoluteCwd(childPath))
            continue;
        entries.push(pick({ name: str(row.name, 255, 1), path: childPath, git: row.git === true ? true : undefined }));
    }
    return pick({
        path,
        parent: optStr(o, "parent", CLI_LIMITS.cwd, 1),
        exists: bool(o.exists),
        git: o.git === true ? true : undefined,
        entries,
        more: o.more === true ? true : undefined,
    });
}
/** A catalog from the computer (or Core). A row that is no valid model name is left out rather than failing the list. */
export function parseCliModelCatalog(value) {
    return guard(() => modelCatalog(rec(value)));
}
function modelCatalog(o) {
    const models = [];
    const seen = new Set();
    for (const entry of arr(o.models, CLI_MODEL_LIMITS.models)) {
        const row = rec(entry);
        if (!isCliModel(row.id) || seen.has(row.id))
            continue;
        seen.add(row.id);
        const label = typeof row.label === "string" && row.label.trim() ? row.label.trim().slice(0, CLI_MODEL_LIMITS.label) : row.id;
        const description = typeof row.description === "string" && row.description.trim() ? row.description.trim().slice(0, CLI_MODEL_LIMITS.description) : undefined;
        const efforts = Array.isArray(row.efforts) ? [...new Set(row.efforts.filter((level) => typeof level === "string" && level.length <= 32))].slice(0, 16) : undefined;
        const provider = typeof row.provider === "string" && row.provider.trim() ? row.provider.trim().slice(0, CLI_MODEL_LIMITS.provider) : undefined;
        const providerLabel = typeof row.providerLabel === "string" && row.providerLabel.trim() ? row.providerLabel.trim().slice(0, CLI_MODEL_LIMITS.providerLabel) : undefined;
        const providerBadge = typeof row.providerBadge === "string" && row.providerBadge.trim() ? row.providerBadge.trim().slice(0, CLI_MODEL_LIMITS.providerBadge) : undefined;
        const providerKind = row.providerKind === "plan" || row.providerKind === "api" ? row.providerKind : undefined;
        models.push(pick({ id: row.id, label, description, efforts, provider, providerLabel, providerBadge, providerKind }));
    }
    return pick({
        models,
        current: isCliModel(o.current) ? o.current : undefined,
        currentEffort: typeof o.currentEffort === "string" && o.currentEffort.length <= 32 && o.currentEffort ? o.currentEffort : undefined,
    });
}
export function parseCliOpArgs(op, value) {
    if (!isCliOp(op))
        return null;
    return guard(() => ARGS_PARSERS[op](rec(value)));
}
/** Validates the `result` of a successful cli.reply for the op it answers. */
export function parseCliOpResult(op, value) {
    if (!isCliOp(op))
        return null;
    return guard(() => RESULT_PARSERS[op](rec(value)));
}
// A cli.reply result is typed per op by parseCliOpResult once Core knows which
// op the opId belongs to; here it only has to be bounded plain JSON.
const RESULT_MAX_DEPTH = 10;
function plainJson(value, depth) {
    if (value === null || typeof value === "string" || typeof value === "boolean")
        return value;
    if (typeof value === "number") {
        if (!Number.isFinite(value))
            fail();
        return value;
    }
    if (depth >= RESULT_MAX_DEPTH)
        fail();
    if (Array.isArray(value)) {
        if (value.length > 1000)
            fail();
        return value.map((entry) => plainJson(entry, depth + 1));
    }
    const o = rec(value);
    const keys = Object.keys(o);
    if (keys.length > 100)
        fail();
    const out = {};
    for (const k of keys) {
        if (k === "__proto__")
            fail();
        out[k] = plainJson(o[k], depth + 1);
    }
    return out;
}
// ---------------------------------------------------------------------------
// Parsers: messages
function turnDigest(value) {
    if (new TextEncoder().encode(JSON.stringify(value)).length > TURN_BYTES)
        fail();
    const o = rec(value), plan = rec(o.plan);
    const time = (v) => int(v, 0, Number.MAX_SAFE_INTEGER);
    const outcome = oneOf(o.outcome, ["open", "end", "error", "interrupted"]);
    const startedAt = time(o.startedAt), endedAt = o.endedAt === null ? null : time(o.endedAt);
    if ((outcome === "open") !== (endedAt === null) || (endedAt !== null && endedAt < startedAt))
        fail();
    return {
        turnId: str(o.turnId, 256, 1), startedAt, endedAt, outcome,
        prompt: str(o.prompt, 400), reply: str(o.reply, 800),
        plan: { done: arr(plan.done, 128).map(v => str(v, 512)), doing: plan.doing === null ? null : str(plan.doing, 512),
            completed: int(plan.completed, 0, COUNTER_MAX), total: int(plan.total, 0, COUNTER_MAX) },
        events: arr(o.events, 64).map(v => {
            const e = rec(v);
            return { ts: time(e.ts), kind: oneOf(e.kind, ["commit", "push"]), label: str(e.label, 256) };
        }),
        tools: arr(o.tools, 5).map(v => {
            const [name, count] = arr(v, 2);
            return [str(name, 128, 1), int(count, 1, COUNTER_MAX)];
        }),
    };
}
export function parseDeviceCliMessage(value) {
    return guard(() => {
        const o = rec(value);
        switch (o.type) {
            case "cli.turns":
                return { type: "cli.turns", ref: ref(o.ref), deviceNow: int(o.deviceNow, 1, Number.MAX_SAFE_INTEGER),
                    turns: arr(o.turns, 32).flatMap(value => { const digest = guard(() => turnDigest(value)); return digest ? [digest] : []; }) };
            case "cli.sessions":
                return {
                    type: "cli.sessions",
                    full: bool(o.full),
                    upserts: arr(o.upserts, MAX_SESSIONS).map(sessionWire),
                    removes: arr(o.removes, MAX_SESSIONS).map(ref),
                    seq: int(o.seq, 0, COUNTER_MAX),
                };
            case "cli.items":
                return pick({
                    type: "cli.items",
                    ref: ref(o.ref),
                    items: items(o.items),
                    view: present(o, "view") ? oneOf(o.view, ["conversation"]) : undefined,
                    epoch: optInt(o, "epoch", 1, COUNTER_MAX),
                    removeIds: present(o, "removeIds") ? arr(o.removeIds, MAX_ITEMS_PER_MESSAGE).map((entry) => str(entry, CLI_LIMITS.itemId, 1)) : undefined,
                    reset: optBool(o, "reset"),
                    more: optBool(o, "more"),
                    continues: optBool(o, "continues"),
                });
            case "cli.turn":
                return pick({
                    type: "cli.turn",
                    ref: ref(o.ref),
                    turn: int(o.turn, 0, COUNTER_MAX),
                    endedAt: int(o.endedAt, 0, COUNTER_MAX),
                    reason: oneOf(o.reason, CLI_TURN_REASONS),
                    error: optStr(o, "error", CLI_LIMITS.turnError),
                });
            case "cli.suggestion":
                return pick({
                    type: "cli.suggestion",
                    ref: ref(o.ref),
                    text: normalizeCliSuggestion(str(o.text, 4096)),
                    turnId: optStr(o, "turnId", CLI_LIMITS.itemId, 1),
                });
            case "cli.request": {
                const fields = requestFields(o);
                return pick({ type: "cli.request", ref: ref(o.ref), ...fields });
            }
            case "cli.request.resolved":
                return {
                    type: "cli.request.resolved",
                    id: str(o.id, CLI_LIMITS.requestId, 1),
                    by: oneOf(o.by, CLI_REQUEST_RESOLVED_BY),
                };
            case "cli.reply": {
                const ok = bool(o.ok);
                const result = present(o, "result") ? plainJson(rec(o.result), 0) : undefined;
                const error = present(o, "error") ? cliError(o.error) : undefined;
                if (!ok && !error)
                    fail();
                return pick({
                    type: "cli.reply",
                    opId: str(o.opId, CLI_LIMITS.opId, 1),
                    ok,
                    result,
                    error,
                });
            }
            case "cli.term.opened":
                return {
                    type: "cli.term.opened",
                    sid: sid(o.sid),
                    cols: cols(o.cols),
                    rows: rows(o.rows),
                    observe: bool(o.observe),
                };
            case "cli.term.size":
                return { type: "cli.term.size", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
            case "cli.term.closed":
                return pick({
                    type: "cli.term.closed",
                    sid: sid(o.sid),
                    reason: str(o.reason, CLI_LIMITS.reason),
                    exitCode: optInt(o, "exitCode", -0x8000_0000, 0xffff_ffff),
                });
            case "cli.term.error":
                return { type: "cli.term.error", sid: sid(o.sid), code: oneOf(o.code, CLI_ERROR_CODES) };
            case "cli.team.call": {
                const callId = str(o.callId, CLI_LIMITS.opId, 1);
                const requestId = optRequestId(o);
                const args = plainJson(rec(o.args), 0);
                if (o.ref === null) {
                    if (o.command !== "open" || present(o, "native"))
                        fail();
                    return pick({ type: "cli.team.call", callId, requestId, ref: null, command: "open", args });
                }
                const native = present(o, "native") ? (bool(o.native) ? true : undefined) : undefined;
                return pick({
                    type: "cli.team.call",
                    callId,
                    requestId,
                    ref: ref(o.ref),
                    command: str(o.command, 64, 1),
                    args,
                    native,
                });
            }
            case "cli.secret.call":
                return pick({
                    type: "cli.secret.call",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    requestId: optRequestId(o),
                    ref: ref(o.ref),
                    command: str(o.command, 64, 1),
                    args: plainJson(rec(o.args), 0),
                });
            case "cli.todo.call":
                return pick({
                    type: "cli.todo.call",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    requestId: optRequestId(o),
                    ref: ref(o.ref),
                    command: str(o.command, 64, 1),
                    args: plainJson(rec(o.args), 0),
                });
            case "cli.memory.call":
                return pick({
                    type: "cli.memory.call",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    requestId: optRequestId(o),
                    ref: ref(o.ref),
                    command: str(o.command, 64, 1),
                    args: plainJson(rec(o.args), 0),
                });
            case "cli.kb.call":
                return pick({
                    type: "cli.kb.call",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    requestId: optRequestId(o),
                    ref: ref(o.ref),
                    command: str(o.command, 64, 1),
                    args: plainJson(rec(o.args), 0),
                });
            case "cli.accounts":
                return { type: "cli.accounts", accounts: parseCliAccountViews(o.accounts) ?? fail() };
            case "cli.auth":
                return { type: "cli.auth", flow: parseCliAuthFlowView(o.flow) ?? fail() };
            case "cli.reconcile.page.done": {
                const missingOps = present(o, "missingOps")
                    ? arr(o.missingOps, 50).map((entry) => {
                        const item = rec(entry);
                        if (item.status !== "unknown")
                            fail();
                        return {
                            opId: str(item.opId, CLI_LIMITS.opId, 1),
                            status: "unknown",
                            reason: oneOf(item.reason, CLI_RECONCILE_UNKNOWN_REASONS),
                        };
                    })
                    : undefined;
                return pick({
                    type: "cli.reconcile.page.done",
                    syncRoundId: str(o.syncRoundId, CLI_LIMITS.opId, 1),
                    batchId: str(o.batchId, CLI_LIMITS.opId, 1),
                    missingOps,
                });
            }
            case "cli.sync.done": {
                const missingOps = present(o, "missingOps")
                    ? arr(o.missingOps, 50).map((entry) => {
                        const item = rec(entry);
                        if (item.status !== "unknown")
                            fail();
                        return {
                            opId: str(item.opId, CLI_LIMITS.opId, 1),
                            status: "unknown",
                            reason: oneOf(item.reason, CLI_RECONCILE_UNKNOWN_REASONS),
                        };
                    })
                    : undefined;
                return pick({
                    type: "cli.sync.done",
                    syncRoundId: str(o.syncRoundId, CLI_LIMITS.opId, 1),
                    missingOps,
                });
            }
            default:
                return fail();
        }
    });
}
export function parseCoreCliMessage(value) {
    return guard(() => {
        const o = rec(value);
        switch (o.type) {
            case "cli.op": {
                const op = oneOf(o.op, CLI_OPS);
                const args = ARGS_PARSERS[op](rec(o.args));
                return {
                    type: "cli.op",
                    opId: str(o.opId, CLI_LIMITS.opId, 1),
                    op,
                    args,
                    deadlineMs: int(o.deadlineMs, 1, Math.max(CLI_LIMITS.deadlineMs, CLI_OP_TIMEOUT_MS[op])),
                };
            }
            case "cli.term.open":
                return {
                    type: "cli.term.open",
                    sid: sid(o.sid),
                    ref: ref(o.ref),
                    cols: cols(o.cols),
                    rows: rows(o.rows),
                    observe: bool(o.observe),
                };
            case "cli.term.resize":
                return { type: "cli.term.resize", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
            case "cli.term.credit":
                return { type: "cli.term.credit", sid: sid(o.sid), bytes: int(o.bytes, 1, CORE_STREAM_BUFFER_MAX) };
            case "cli.term.close":
                return { type: "cli.term.close", sid: sid(o.sid) };
            case "cli.resync":
                return pick({
                    type: "cli.resync",
                    turnLedger: o.turnLedger === 1 ? 1 : undefined,
                    reconcileOps: present(o, "reconcileOps")
                        ? arr(o.reconcileOps, 50).map((entry) => str(entry, CLI_LIMITS.opId, 1))
                        : undefined,
                    syncRoundId: optStr(o, "syncRoundId", CLI_LIMITS.opId, 1),
                    batchId: optStr(o, "batchId", CLI_LIMITS.opId, 1),
                    hasMore: optBool(o, "hasMore"),
                });
            case "cli.team.result": {
                const ok = bool(o.ok);
                const text = optStr(o, "text", ITEM_TEXT_MAX);
                const data = present(o, "data") ? plainJson(rec(o.data), 0) : undefined;
                const error = optStr(o, "error", CLI_LIMITS.message);
                const status = o.status === "unknown" ? "unknown" : undefined;
                const requestId = optRequestId(o);
                if (!ok && !error)
                    fail();
                return pick({
                    type: "cli.team.result",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    ok,
                    status,
                    uncertain: optBool(o, "uncertain"),
                    requestId,
                    text,
                    data,
                    error,
                });
            }
            case "cli.team.config": {
                const config = parseTeamDeviceConfig(o.config);
                if (!config)
                    fail();
                return { type: "cli.team.config", config };
            }
            case "cli.secret.result": {
                const ok = bool(o.ok);
                const text = optStr(o, "text", ITEM_TEXT_MAX);
                const data = present(o, "data") ? plainJson(rec(o.data), 0) : undefined;
                const error = optStr(o, "error", CLI_LIMITS.message);
                if (!ok && !error)
                    fail();
                return pick({
                    type: "cli.secret.result",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    ok,
                    text,
                    data,
                    error,
                });
            }
            case "cli.todo.result": {
                const ok = bool(o.ok);
                const text = optStr(o, "text", ITEM_TEXT_MAX);
                const data = present(o, "data") ? plainJson(rec(o.data), 0) : undefined;
                const error = optStr(o, "error", CLI_LIMITS.message);
                if (!ok && !error)
                    fail();
                return pick({
                    type: "cli.todo.result",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    ok,
                    text,
                    data,
                    error,
                });
            }
            case "cli.memory.result": {
                const ok = bool(o.ok);
                const text = optStr(o, "text", ITEM_TEXT_MAX);
                const data = present(o, "data") ? plainJson(rec(o.data), 0) : undefined;
                const error = optStr(o, "error", CLI_LIMITS.message);
                if (!ok && !error)
                    fail();
                return pick({
                    type: "cli.memory.result",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    ok,
                    text,
                    data,
                    error,
                });
            }
            case "cli.kb.result": {
                const ok = bool(o.ok);
                const text = optStr(o, "text", ITEM_TEXT_MAX);
                const data = present(o, "data") ? plainJson(rec(o.data), 0) : undefined;
                const error = optStr(o, "error", CLI_LIMITS.message);
                if (!ok && !error)
                    fail();
                return pick({
                    type: "cli.kb.result",
                    callId: str(o.callId, CLI_LIMITS.opId, 1),
                    ok,
                    text,
                    data,
                    error,
                });
            }
            default:
                return fail();
        }
    });
}
export function parseClientMessage(value) {
    return guard(() => {
        const o = rec(value);
        switch (o.type) {
            case "sub.list":
                return { type: "sub.list" };
            case "sub.session":
                return pick({
                    type: "sub.session",
                    key: key(o.key),
                    known: present(o, "known") ? arr(o.known, 200).map(v => str(v, 512, 66)) : undefined,
                    sync: o.sync === 2 ? 2 : undefined,
                    view: present(o, "view") ? oneOf(o.view, ["conversation"]) : undefined,
                });
            case "unsub.session":
                return { type: "unsub.session", key: key(o.key) };
            case "term.open":
                return {
                    type: "term.open",
                    req: str(o.req, CLI_LIMITS.req, 1),
                    key: key(o.key),
                    cols: cols(o.cols),
                    rows: rows(o.rows),
                    observe: bool(o.observe),
                };
            case "term.resize":
                return { type: "term.resize", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
            case "term.credit":
                return { type: "term.credit", sid: sid(o.sid), bytes: int(o.bytes, 1, CORE_STREAM_BUFFER_MAX) };
            case "term.close":
                return { type: "term.close", sid: sid(o.sid) };
            case "ping":
                return { type: "ping" };
            default:
                return fail();
        }
    });
}
export function parseServerMessage(value) {
    return guard(() => {
        const o = rec(value);
        switch (o.type) {
            case "list":
                return pick({
                    type: "list",
                    devices: arr(o.devices, CLI_LIMITS.devices).map(deviceView),
                    sessions: arr(o.sessions, CLI_LIMITS.listSessions).map(sessionView),
                    continues: optBool(o, "continues"),
                });
            case "list.delta":
                return pick({
                    type: "list.delta",
                    continues: optBool(o, "continues"),
                    summarySettingsChanged: optBool(o, "summarySettingsChanged"),
                    upserts: arr(o.upserts, CLI_LIMITS.listSessions).map(sessionView),
                    removes: arr(o.removes, CLI_LIMITS.listSessions).map(key),
                    devices: present(o, "devices") ? arr(o.devices, CLI_LIMITS.devices).map(deviceView) : undefined,
                });
            case "items":
                return pick({
                    type: "items",
                    key: key(o.key),
                    items: items(o.items),
                    view: present(o, "view") ? oneOf(o.view, ["conversation"]) : undefined,
                    epoch: optInt(o, "epoch", 1, COUNTER_MAX),
                    removeIds: present(o, "removeIds") ? arr(o.removeIds, MAX_ITEMS_PER_MESSAGE).map((entry) => str(entry, CLI_LIMITS.itemId, 1)) : undefined,
                    reset: optBool(o, "reset"),
                    more: optBool(o, "more"),
                    nextBefore: optStr(o, "nextBefore", CLI_LIMITS.itemId + 32, 1),
                    continues: optBool(o, "continues"),
                    snapshot: present(o, "snapshot") ? arr(o.snapshot, 200).map(v => str(v, 512, 66)) : undefined,
                });
            case "telemetry":
                return pick({
                    type: "telemetry",
                    key: key(o.key),
                    telemetry: present(o, "telemetry") ? guard(() => sessionTelemetry(rec(o.telemetry))) ?? undefined : undefined,
                });
            case "suggestion":
                return pick({
                    type: "suggestion",
                    key: key(o.key),
                    text: normalizeCliSuggestion(str(o.text, 4096)),
                    id: optStr(o, "id", CLI_LIMITS.itemId, 1),
                    turnId: optStr(o, "turnId", CLI_LIMITS.itemId, 1),
                    source: present(o, "source") ? oneOf(o.source, CLI_SUGGESTION_SOURCES) : undefined,
                });
            case "term.opened":
                return {
                    type: "term.opened",
                    req: str(o.req, CLI_LIMITS.req, 1),
                    sid: sid(o.sid),
                    cols: cols(o.cols),
                    rows: rows(o.rows),
                    observe: bool(o.observe),
                };
            case "term.size":
                return { type: "term.size", sid: sid(o.sid), cols: cols(o.cols), rows: rows(o.rows) };
            case "term.closed":
                return { type: "term.closed", sid: sid(o.sid), reason: str(o.reason, CLI_LIMITS.reason) };
            case "error":
                return pick({
                    type: "error",
                    code: oneOf(o.code, CLI_ERROR_CODES),
                    req: optStr(o, "req", CLI_LIMITS.req, 1),
                    message: optStr(o, "message", CLI_LIMITS.message),
                });
            case "summary":
                return pick({
                    type: "summary",
                    waiting: int(o.waiting, 0, 1_000_000),
                    running: int(o.running, 0, 1_000_000),
                    paused: present(o, "paused") ? bool(o.paused) : undefined,
                });
            case "requests": {
                const sessionKey = key(o.key);
                const requests = arr(o.requests, CLI_LIMITS.requestsPerSession).map(requestView);
                // a requests message is one session's list
                if (requests.some((request) => request.key !== sessionKey))
                    fail();
                return { type: "requests", key: sessionKey, requests };
            }
            case "request.resolved":
                return {
                    type: "request.resolved",
                    key: key(o.key),
                    id: str(o.id, CLI_LIMITS.requestId, 1),
                    by: oneOf(o.by, CLI_REQUEST_RESOLVED_BY),
                };
            case "queue":
                return { type: "queue", queue: queueView(o.queue) };
            case "workbench":
                return { type: "workbench", sessions: arr(o.sessions, CLI_LIMITS.listSessions).map(workbenchSession) };
            case "cli.team": {
                if (present(o, "runs")) {
                    return { type: "cli.team", runs: parseTeamRuns(o.runs) };
                }
                if (present(o, "run")) {
                    const run = parseTeamRun(o.run);
                    if (!run)
                        fail();
                    return { type: "cli.team", run };
                }
                fail();
            }
            case "attention":
                return {
                    type: "attention",
                    sessions: arr(o.sessions, CLI_LIMITS.listSessions).map(attentionView),
                    needsYou: int(o.needsYou, 0, 1_000_000),
                    unread: int(o.unread, 0, 1_000_000),
                    ...(present(o, "mobileCompletions")
                        ? { mobileCompletions: arr(o.mobileCompletions, CLI_LIMITS.listSessions).map(attentionView) }
                        : {}),
                };
            case "cli.accounts":
                return { type: "cli.accounts", deviceId: deviceIdOf(o.deviceId), accounts: parseCliAccountViews(o.accounts) ?? fail() };
            case "cli.auth":
                return { type: "cli.auth", flow: parseCliAuthFlowView(o.flow) ?? fail() };
            case "pong":
                return { type: "pong" };
            default:
                return fail();
        }
    });
}
/** A user record that is only a CLI command's bookkeeping (`/model`, `/compact`…): the command
 * line, its arguments, its local output or the caveat Claude Code writes before them. */
const CLI_COMMAND_RECORD = /^\s*(?:<(command-name|command-message|command-args|local-command-stdout|local-command-stderr|local-command-caveat)>[\s\S]*?<\/\1>\s*)+$/;
export function isCliCommandRecord(text) {
    return CLI_COMMAND_RECORD.test(text) || /^\/compact(?:[ \t][^\r\n]*)?$/i.test(text.trim());
}
/** Internal slash commands sent alongside a message (`/model`, `/effort`) that
 * update CLI settings without producing a visible user turn in the transcript. */
const HIDDEN_QUEUE_COMMAND = /^\/(?:model|effort)[ \t]+\S[^\r\n]*$/i;
export function isHiddenQueueCommand(text) {
    return HIDDEN_QUEUE_COMMAND.test(text.trim());
}
export const CLI_COMPACT_TEXT = "上下文已压缩";
export function isCliCompactNotice(text) {
    return text === CLI_COMPACT_TEXT || text.startsWith(`${CLI_COMPACT_TEXT} · `);
}
/** The line Claude Code records when the user stops a turn ("[Request interrupted by user]", or "… for tool use"
 * when it was stopped at a tool). It is not the user's words. */
const INTERRUPT_RECORD = /^\[Request interrupted by user(?: for tool use)?\]$/;
export function isInterruptRecord(text) {
    return INTERRUPT_RECORD.test(text.trim());
}
/** Claude Code records text that reached it as a paste inside `<pasted_content id="…">` tags
 * (the closing tag repeats the id). The tags are not the user's words. */
const PASTED_CONTENT_TAG = /<\/?pasted_content(?:\s+id="[^"<>\n]*")?\s*>/g;
export function unwrapPastedContent(text) {
    if (!text.includes("pasted_content"))
        return text;
    const unwrapped = text.replace(PASTED_CONTENT_TAG, "");
    return unwrapped === text ? text : unwrapped.trim();
}
export function parseCliPasteRanges(text, value) {
    if (typeof text !== "string" || !Array.isArray(value) || !value.length || value.length > 200)
        return;
    const ranges = [];
    let end = 0;
    const splitsPair = (at) => at > 0 && at < text.length &&
        text.charCodeAt(at - 1) >= 0xd800 && text.charCodeAt(at - 1) <= 0xdbff &&
        text.charCodeAt(at) >= 0xdc00 && text.charCodeAt(at) <= 0xdfff;
    for (const row of value) {
        if (!row || !Number.isSafeInteger(row.start) || !Number.isSafeInteger(row.length))
            return;
        const { start, length } = row;
        if (start < end || length < 1 || start + length > text.length || splitsPair(start) || splitsPair(start + length))
            return;
        ranges.push({ start, length });
        end = start + length;
    }
    return ranges;
}
export function splitCliPastes(text, ranges) {
    const valid = parseCliPasteRanges(text, ranges);
    if (!valid)
        return { text, pastes: [] };
    const pastes = [];
    const parts = [];
    let end = 0;
    for (const { start, length } of valid) {
        const part = text.slice(end, start).trim();
        if (part)
            parts.push(part);
        end = start + length;
        pastes.push(text.slice(start, end));
    }
    const rest = text.slice(end).trim();
    if (rest)
        parts.push(rest);
    return { text: parts.join("\n\n"), pastes };
}
const USER_REPLY_COMMENT_LINE = /^[ \t]*<!--\s*reply(?:\s+\d+)?\s*-->[ \t]*$/i;
const USER_REPLY_COMMENT_LINE_ANY = /(?:^|\r?\n)[ \t]*<!--\s*reply(?:\s+\d+)?\s*-->[ \t]*(?:\r?\n|$)/i;
const USER_BLOCKQUOTE_LINE = /^[ \t]*>[ \t]?(.*)$/;
const AGY_INLINE_QUOTE = /@\[Quote(?::\s*([^\]]+))?\]/gi;
const AGY_INLINE_QUOTE_ANY = /@\[Quote(?::|\])/i;
export function hasUserQuoteMarkup(text) {
    return USER_REPLY_COMMENT_LINE_ANY.test(text) || AGY_INLINE_QUOTE_ANY.test(text);
}
function appendUserTextChunk(parts, rawChunk) {
    if (!rawChunk)
        return;
    if (!AGY_INLINE_QUOTE_ANY.test(rawChunk)) {
        if (rawChunk.trim())
            parts.push({ kind: "text", segments: [{ kind: "text", text: rawChunk }] });
        return;
    }
    let segments = [];
    const flushSegments = () => {
        while (segments.length) {
            const first = segments[0];
            if (first.kind === "text" && first.text === "")
                segments.shift();
            else
                break;
        }
        while (segments.length) {
            const last = segments[segments.length - 1];
            if (last.kind === "text" && last.text === "")
                segments.pop();
            else
                break;
        }
        if (segments.length)
            parts.push({ kind: "text", segments });
        segments = [];
    };
    let cursor = 0;
    let afterChip = false;
    for (const match of rawChunk.matchAll(AGY_INLINE_QUOTE)) {
        const index = match.index ?? 0;
        let before = rawChunk.slice(cursor, index);
        if (afterChip)
            before = before.replace(/^[ \t]+/, "");
        const excerpt = match[1]?.trim();
        if (excerpt) {
            before = before.replace(/[ \t]+$/, "").replace(/\n+$/, "");
            if (before)
                segments.push({ kind: "text", text: before });
            flushSegments();
            parts.push({ kind: "quote", text: excerpt });
            afterChip = true;
        }
        else {
            before = before.replace(/[ \t]+$/, "");
            if (before)
                segments.push({ kind: "text", text: before });
            segments.push({ kind: "quoteChip" });
            afterChip = true;
        }
        cursor = index + match[0].length;
    }
    let tail = rawChunk.slice(cursor);
    if (afterChip)
        tail = tail.replace(/^[ \t]+/, "");
    if (tail)
        segments.push({ kind: "text", text: tail });
    flushSegments();
}
/** Parses Claude Code `<!-- reply N -->` quote-replies and Antigravity `@[Quote]` markers
 * into structured quote blocks and text segments. Plain messages pass through untouched. */
export function parseUserMessageParts(text) {
    if (!hasUserQuoteMarkup(text)) {
        return text ? [{ kind: "text", segments: [{ kind: "text", text }] }] : [];
    }
    const normalized = text.replace(/\r\n?/g, "\n");
    if (!USER_REPLY_COMMENT_LINE_ANY.test(normalized)) {
        const parts = [];
        appendUserTextChunk(parts, normalized);
        return parts;
    }
    const lines = normalized.split("\n");
    const parts = [];
    let textLines = [];
    const flushText = () => {
        while (textLines.length && textLines[0].trim() === "")
            textLines.shift();
        while (textLines.length && textLines[textLines.length - 1].trim() === "")
            textLines.pop();
        if (textLines.length)
            appendUserTextChunk(parts, textLines.join("\n"));
        textLines = [];
    };
    let i = 0;
    while (i < lines.length) {
        if (USER_REPLY_COMMENT_LINE.test(lines[i])) {
            flushText();
            i++;
            while (i < lines.length && lines[i].trim() === "")
                i++;
            const quoteLines = [];
            while (i < lines.length) {
                const quoted = USER_BLOCKQUOTE_LINE.exec(lines[i]);
                if (!quoted)
                    break;
                quoteLines.push(quoted[1]);
                i++;
            }
            while (quoteLines.length && quoteLines[quoteLines.length - 1].trim() === "")
                quoteLines.pop();
            const quoteText = quoteLines.join("\n").trim();
            if (quoteText)
                parts.push({ kind: "quote", text: quoteText });
            while (i < lines.length && lines[i].trim() === "")
                i++;
            continue;
        }
        textLines.push(lines[i]);
        i++;
    }
    flushText();
    return parts;
}
export function isPlainUserMessageParts(parts) {
    return parts.length === 1 && parts[0].kind === "text" && parts[0].segments.length === 1 && parts[0].segments[0].kind === "text";
}
export const CLI_NOTE_CONTEXT = 32;
export function parseCliNoteContext(value) {
    if (value === undefined)
        return;
    return guard(() => {
        const o = rec(value);
        return { prefix: str(o.prefix, CLI_NOTE_CONTEXT), suffix: str(o.suffix, CLI_NOTE_CONTEXT) };
    }) ?? undefined;
}
const ANNOTATION_OPEN = "引用「";
const ANNOTATION_MID = "」\n注释：";
const ANNOTATION_ATTACHMENT_BREAK = /\n\n(?=(?:附件|文件|图片|视频)：)/;
function findNextAnnotationOpen(text, from) {
    let searchFrom = from;
    while (searchFrom < text.length) {
        const idx = text.indexOf(ANNOTATION_OPEN, searchFrom);
        if (idx === -1)
            return -1;
        const atBoundary = idx === 0 || (idx >= 2 && text.slice(idx - 2, idx) === "\n\n");
        if (atBoundary) {
            const midAt = text.indexOf(ANNOTATION_MID, idx + ANNOTATION_OPEN.length);
            if (midAt !== -1) {
                const between = text.slice(idx + ANNOTATION_OPEN.length, midAt);
                if (!between.includes("\n\n" + ANNOTATION_OPEN))
                    return idx;
            }
        }
        searchFrom = idx + ANNOTATION_OPEN.length;
    }
    return -1;
}
/** Splits serialized inline annotations (`引用「...」\n注释：...`) out of a sent user message
 * while leaving side-chat quotes (`引用「...」\n\n...`) and plain text untouched. */
export function parseSentAnnotations(raw) {
    const normalized = raw.replace(/\r\n?/g, "\n");
    if (!normalized.includes(ANNOTATION_OPEN) || !normalized.includes(ANNOTATION_MID)) {
        return { text: raw, annotations: [] };
    }
    const annotations = [];
    const textChunks = [];
    let cursor = 0;
    while (cursor < normalized.length) {
        const openAt = findNextAnnotationOpen(normalized, cursor);
        if (openAt === -1) {
            const rest = normalized.slice(cursor).trim();
            if (rest)
                textChunks.push(rest);
            break;
        }
        const before = normalized.slice(cursor, openAt).trim();
        if (before)
            textChunks.push(before);
        const quoteStart = openAt + ANNOTATION_OPEN.length;
        const midAt = normalized.indexOf(ANNOTATION_MID, quoteStart);
        const quote = normalized.slice(quoteStart, midAt);
        const bodyStart = midAt + ANNOTATION_MID.length;
        let bodyEnd = normalized.length;
        const nextOpen = findNextAnnotationOpen(normalized, bodyStart);
        if (nextOpen !== -1)
            bodyEnd = Math.min(bodyEnd, nextOpen - 2);
        const attachMatch = ANNOTATION_ATTACHMENT_BREAK.exec(normalized.slice(bodyStart));
        if (attachMatch)
            bodyEnd = Math.min(bodyEnd, bodyStart + attachMatch.index);
        const body = normalized.slice(bodyStart, bodyEnd).trim();
        if (body) {
            annotations.push({ quote, body });
        }
        else {
            const verbatim = normalized.slice(openAt, bodyEnd).trim();
            if (verbatim)
                textChunks.push(verbatim);
        }
        cursor = bodyEnd;
        while (cursor < normalized.length && normalized[cursor] === "\n")
            cursor++;
    }
    if (!annotations.length)
        return { text: raw, annotations: [] };
    return { text: textChunks.join("\n\n"), annotations };
}
const LEADING_MEMORY_CONTEXT_CAPTURE = /^\s*<nexbot-memory-context\b[^>]*>([\s\S]*?)(?:<\/nexbot-memory-context>\s*|$)/;
const MEMORY_CONTEXT_HEADING = /^#{1,3}\s*NexBot\s+(自动召回记忆|项目记忆摘要)(?:[（(]([^）)]+)[）)])?\s*$/;
const MEMORY_CONTEXT_BULLET = /^-\s*\[([^\]]+)\]\s*(.+)$/;
const MEMORY_KIND_LABELS = {
    decision: "决策",
    rule: "规范",
    lesson: "经验",
    fact: "事实",
    observation: "观察",
};
function comparableMemoryText(text) {
    return text.replace(/\s+/g, " ").replace(/[。！!.?？]+$/, "").trim();
}
/** Extracts an automatically prepended `<nexbot-memory-context>` envelope from a user prompt so UI
 * bubbles, copy/edit actions, titles, and timelines show only the user's own words while the recalled
 * memories can be displayed in their dedicated disclosure row. */
export function parseLeadingMemoryContext(raw) {
    if (!raw || !raw.includes("<nexbot-memory-context"))
        return { text: raw, memory: null };
    const base = unwrapPastedContent(raw);
    const normalized = base.includes("\r") ? base.replace(/\r\n?/g, "\n") : base;
    const match = LEADING_MEMORY_CONTEXT_CAPTURE.exec(normalized);
    if (!match)
        return { text: raw, memory: null };
    const rawBlock = match[0].trim();
    const inner = match[1].replace(/<\\\/nexbot-memory-context/gi, "</nexbot-memory-context").trim();
    const text = normalized.slice(match[0].length).replace(/^\n+/, "");
    if (!inner)
        return { text, memory: null };
    let mode = "recall";
    let heading = "自动召回记忆";
    let project = "";
    const items = [];
    for (const rawLine of inner.split("\n")) {
        const line = rawLine.trim();
        if (!line)
            continue;
        const headMatch = MEMORY_CONTEXT_HEADING.exec(line);
        if (headMatch) {
            heading = headMatch[1];
            mode = heading.includes("摘要") ? "index" : "recall";
            project = (headMatch[2] ?? "").trim();
            continue;
        }
        const bullet = MEMORY_CONTEXT_BULLET.exec(line);
        if (bullet) {
            const rawTag = bullet[1].trim();
            const body = bullet[2].trim();
            let kind = "fact";
            let kindLabel = rawTag;
            let kbSlug;
            if (rawTag.startsWith("知识库:")) {
                kind = "kb";
                kindLabel = "知识库";
                kbSlug = rawTag.slice("知识库:".length).trim() || undefined;
            }
            else {
                const lower = rawTag.toLowerCase();
                if (lower in MEMORY_KIND_LABELS) {
                    kind = lower;
                    kindLabel = MEMORY_KIND_LABELS[kind];
                }
            }
            let title = body;
            let snippet = "";
            const mid = Math.floor(body.length / 2);
            if (body.length >= 3 && body[mid] === "：" && body.slice(0, mid).trim() === body.slice(mid + 1).trim()) {
                title = body.slice(0, mid).trim();
            }
            else {
                const sep = body.indexOf("：");
                if (sep > 0) {
                    title = body.slice(0, sep).trim();
                    snippet = body.slice(sep + 1).trim();
                }
            }
            if (snippet && comparableMemoryText(snippet) === comparableMemoryText(title)) {
                snippet = "";
            }
            items.push({ kind, kindLabel, ...(kbSlug ? { kbSlug } : {}), title, snippet });
        }
        else if (!/^#{1,3}\s*/.test(line)) {
            items.push({ kind: "fact", kindLabel: "记忆", title: line, snippet: "" });
        }
    }
    if (!items.length)
        return { text, memory: null };
    return {
        text,
        memory: {
            mode,
            heading,
            ...(project ? { project } : {}),
            items,
            raw: rawBlock,
        },
    };
}
/** Removes any leading `<nexbot-memory-context>` block from a user message. */
export function stripLeadingMemoryContext(raw) {
    return parseLeadingMemoryContext(raw).text;
}
/** Clean preview of a user message for session titles and timelines:
 * unwraps `<pasted_content>`, strips `<nexbot-memory-context>`, and prefers the user's own reply over reply/quote markup. */
export function summarizeUserMessage(text) {
    const unwrapped = stripLeadingMemoryContext(unwrapPastedContent(text));
    const parsedAnn = parseSentAnnotations(unwrapped);
    const source = parsedAnn.annotations.length ? parsedAnn.text : unwrapped;
    if (!source)
        return parsedAnn.annotations.length ? `${parsedAnn.annotations.length} 条注释` : "";
    if (!hasUserQuoteMarkup(source)) {
        return parsedAnn.annotations.length ? `${source} · ${parsedAnn.annotations.length} 条注释` : source;
    }
    const parts = parseUserMessageParts(source);
    const textChunks = [];
    let firstQuote = "";
    let sawChip = false;
    for (const part of parts) {
        if (part.kind === "quote") {
            if (!firstQuote && part.text.trim())
                firstQuote = part.text.replace(/\s+/g, " ").trim();
            continue;
        }
        const pieceParts = [];
        for (const seg of part.segments) {
            if (seg.kind === "quoteChip") {
                sawChip = true;
            }
            else {
                const cleaned = seg.text.replace(/\s+/g, " ").trim();
                if (cleaned)
                    pieceParts.push(cleaned);
            }
        }
        if (pieceParts.length)
            textChunks.push(pieceParts.join(" "));
    }
    const summary = textChunks.length ? textChunks.join(" ") : firstQuote || (sawChip ? "引用消息" : "");
    if (!summary && parsedAnn.annotations.length)
        return `${parsedAnn.annotations.length} 条注释`;
    return parsedAnn.annotations.length ? `${summary} · ${parsedAnn.annotations.length} 条注释` : summary;
}
/** Why a model call failed, in a few words, for an error the CLI recorded ("API Error: …").
 * Null for any other notice. The provider's raw wording is never shown. */
export function modelFailureReason(text) {
    const raw = text.trim();
    if (!raw)
        return null;
    const apiPrefixed = /^(api error|api_error)\b|request rejected|overloaded_error|rate_limit_error|authentication_error|invalid_request_error|\bHTTP (4|5)\d\d\b/i.test(raw);
    const bareTransportOrServer = !raw.startsWith("{") && /\b(?:connection (?:error|reset|closed|lost|refused|timed out)|fetch failed|premature close|stream disconnected|socket hang up|terminated|internal server error|bad gateway|service unavailable|gateway timeout|too many requests|rate[\s_-]?limit(?:ed| exceeded)?|request timed out|timed out|overloaded|ECONNRESET|ECONNREFUSED|ECONNABORTED|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|EPIPE)\b/i.test(raw);
    if (!apiPrefixed && !bareTransportOrServer)
        return null;
    const status = Number(/\((\d{3})\)|HTTP (\d{3})|\b(\d{3})\b/.exec(raw)?.slice(1).find(Boolean) ?? 0);
    if (/credit|quota|usage limit|billing|balance|insufficient|余额|额度/i.test(raw))
        return "模型服务的额度已用完";
    if (status === 429 || /rate.?limit|too many requests/i.test(raw))
        return "模型服务请求太频繁，被限流了";
    if (status === 401 || status === 403 || /authentication|api key|unauthori[sz]ed|forbidden|permission/i.test(raw))
        return "模型服务的密钥无效或没有权限";
    if (/context|too long|maximum.*tokens|prompt is too long/i.test(raw))
        return "对话内容超出了模型的上下文长度";
    if (status === 404 || /model.*not.*(found|exist|available)/i.test(raw))
        return "找不到这个模型，请换一个模型";
    if (status === 408 || status === 504 || /gateway timeout|request timed out|timed out|ETIMEDOUT/i.test(raw))
        return "模型服务响应超时";
    if (status === 529 || status >= 500 || /overloaded|unavailable|internal server|bad gateway/i.test(raw))
        return "模型服务暂时不可用";
    if (/timeout|ECONN|ENOTFOUND|EAI_AGAIN|EPIPE|network|fetch failed|socket|connection (?:error|reset|closed|lost|refused)|premature close|stream disconnected|\bterminated\b/i.test(raw))
        return "连接不上模型服务";
    return "模型服务返回了错误";
}
/** Effective sort score (higher = earlier): user-defined sortOrder first, else real createdAt, else lastActivityAt. */
export function sessionSortScore(session) {
    return session.sortOrder ?? session.createdAt ?? session.lastActivityAt;
}
/** User-defined sortOrder descending (when set), falling back to createdAt descending, then lastActivityAt descending, then key. */
export function compareSessionsByOrder(a, b) {
    const scoreDiff = sessionSortScore(b) - sessionSortScore(a);
    if (scoreDiff !== 0)
        return scoreDiff;
    const createdA = a.createdAt ?? a.lastActivityAt;
    const createdB = b.createdAt ?? b.lastActivityAt;
    return createdB - createdA || b.lastActivityAt - a.lastActivityAt || a.key.localeCompare(b.key);
}
/** Computes the minimal `sortOrder` updates to place `movingKey` before or after `targetKey` among `siblings`. */
export function computeSessionSortUpdates(siblings, movingKey, targetKey, after) {
    if (movingKey === targetKey)
        return [];
    const ordered = [...siblings].sort(compareSessionsByOrder);
    const from = ordered.findIndex((s) => s.key === movingKey);
    if (from < 0)
        return [];
    const [moving] = ordered.splice(from, 1);
    const targetIdx = ordered.findIndex((s) => s.key === targetKey);
    if (targetIdx < 0)
        return [];
    const insertAt = targetIdx + (after ? 1 : 0);
    if (insertAt === from)
        return [];
    ordered.splice(insertAt, 0, moving);
    const above = insertAt > 0 ? sessionSortScore(ordered[insertAt - 1]) : undefined;
    const below = insertAt + 1 < ordered.length ? sessionSortScore(ordered[insertAt + 1]) : undefined;
    if (above === undefined && below !== undefined) {
        return [{ key: movingKey, sortOrder: below + 1 }];
    }
    if (below === undefined && above !== undefined) {
        return [{ key: movingKey, sortOrder: above - 1 }];
    }
    if (above !== undefined && below !== undefined) {
        const mid = (above + below) / 2;
        if (mid < above && mid > below) {
            return [{ key: movingKey, sortOrder: mid }];
        }
        let start = insertAt - 1;
        const end = insertAt + 1;
        const anchor = sessionSortScore(ordered[end]);
        while (start > 0 && sessionSortScore(ordered[start - 1]) <= anchor + (end - start + 1)) {
            start -= 1;
        }
        const updates = [];
        for (let i = start; i <= end - 1; i += 1) {
            const nextScore = anchor + (end - i);
            if (ordered[i].sortOrder !== nextScore) {
                updates.push({ key: ordered[i].key, sortOrder: nextScore });
            }
        }
        return updates;
    }
    return [];
}
