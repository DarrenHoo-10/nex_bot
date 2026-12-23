import { parseSentAnnotations, parseUserMessageParts, summarizeUserMessage, unwrapPastedContent } from "./cli-agents.ts";
// What a turn was about, in a line a person reads: the device ledger stores requests this way, and the timeline
// also cleans what older devices stored raw. Wrappers that clients, harnesses and NexAgent teams put around a
// message are not the user's words.
const TEAM_ENVELOPE = /^\s*<!--\s*nexagent-team:([\s\S]*?)(?:-->\s*([\s\S]*))?$/;
const TEAM_HEAD = /^\s*\[NexAgent team\]\s+From\s+([^\s·]+)\s+·\s+([^\s·]+)\s+·\s+([^\n]*)\n*([\s\S]*)$/;
const TEAM_POINTERS = [
    [/^\s*\[NexAgent\]\s+The lead assigned you a task\b/, "接到任务"],
    [/^\s*\[NexAgent\]\s+You have \d+ new team messages?\b/, "查看团队消息"],
    [/^\s*\[NexAgent\]\s+Your turn ended without a report\b/, "提醒汇报"],
];
/** Lines that only say a turn was prompted. A bar prefers anything else. */
export const ROUTINE_REQUESTS = new Set(["查看团队消息", "提醒汇报", "继续目标"]);
/** A line requestText() made from a NexAgent team message rather than from the user's words. */
export const TEAM_LINE = /^(?:接到任务|跟进|答复|提醒|查看团队消息|提醒汇报|\S+ (?:汇报|提问|求助))(?: · |$)/;
// Codex puts attachments and quoted replies above the request itself.
const CODEX_REQUEST = /^#{1,3}\s*My request for Codex:[^\S\n]*\n?/m;
const CODEX_PREAMBLE = /^\s*#\s*(Files mentioned by the user|Response annotations|Context from my IDE setup)\b/;
const CODEX_GOAL = /^\s*<codex_internal_context\s+source="user_goal"[^>]*>\s*User set the goal:\s*"([\s\S]*?)(?:"\s*\n|"?\s*<\/codex_internal_context>|"?$)/;
const CODEX_CONTINUE = /^\s*<codex_internal_context\s+source="goal"/;
export const LEADING_MEMORY_CONTEXT = /^\s*<nexbot-memory-context\b[^>]*>[\s\S]*?(?:<\/nexbot-memory-context>\s*|$)/;
/** Whether a user item in a CLI transcript was injected by the NexAgent team scheduler rather than a direct prompt. */
export function isTeamPromptText(raw) {
    const cleaned = (raw ?? "").replace(/\r\n?/g, "\n").replace(LEADING_MEMORY_CONTEXT, "");
    return TEAM_ENVELOPE.test(cleaned) || TEAM_HEAD.test(cleaned) || TEAM_POINTERS.some(([pattern]) => pattern.test(cleaned));
}
const CONTEXT_BLOCK = /<(persona-context|nexbot-memory-context|system-reminder|environment_context|user_instructions|codex_internal_context|local-command-stdout|local-command-stderr|local-command-caveat|command-message|command-args|ide_[a-z_]+|user-prompt-submit-hook|task-notification|agent-message|cross-session-message|teammate-message|bash-stdout|bash-stderr)\b[^>]*>[\s\S]*?(?:<\/\1>|$)/g;
const COMMAND_NAME = /<command-name>\s*([^<\s]*)\s*<\/command-name>/;
const BASH_INPUT = /<bash-input>([\s\S]*?)(?:<\/bash-input>|$)/;
const IMAGE = /!\[[^\]\n]*\](?:\([^)\s]*\)?)?|<image\b[^>]*>(?:\s*<\/image>)?|\[Image #\d+\]/g;
function jsonString(raw) {
    try {
        return JSON.parse(`"${raw}"`);
    }
    catch {
        return raw.replace(/\\(.)/g, "$1");
    }
}
/** The fields of a team card. A clipped digest cut its JSON short, so read what survived field by field. */
function teamMeta(json) {
    try {
        const meta = JSON.parse(json.trim());
        if (meta && typeof meta === "object")
            return Object.fromEntries(Object.entries(meta).filter(([, v]) => typeof v === "string"));
    }
    catch { /* clipped */ }
    const meta = {};
    for (const key of ["kind", "heading", "subtitle", "brief"]) {
        const found = new RegExp(`"${key}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)`).exec(json);
        if (found)
            meta[key] = jsonString(found[1]);
    }
    return meta;
}
/** A team message as one line: who sent it, what kind, and its subject or first line. */
function teamLine(kind, from, subject, body) {
    const who = from.split(" · ")[0].trim();
    const join = (head, tail) => tail ? `${head} · ${tail}` : head;
    const first = firstLine(body);
    switch (kind) {
        case "task": return join("接到任务", subject);
        case "followup":
        case "message": return join("跟进", first || subject.replace(/^跟进要求\s*·\s*/, ""));
        case "report":
        case "review":
        case "done": return join(`${who} 汇报`, subject);
        case "question": return join(`${who} 提问`, subject || first);
        case "answer": return join("答复", subject || first);
        case "escalation": return join(`${who} 求助`, subject || first);
        case "nudge": return join("提醒", subject);
        default: return subject || first || who;
    }
}
function team(text) {
    const envelope = TEAM_ENVELOPE.exec(text);
    if (envelope) {
        const meta = teamMeta(envelope[1]);
        const head = TEAM_HEAD.exec(envelope[2] ?? "");
        return teamLine(meta.kind ?? head?.[2] ?? "", meta.heading ?? head?.[1] ?? "", (meta.subtitle ?? head?.[3] ?? "").trim(), head?.[4] ?? "");
    }
    const head = TEAM_HEAD.exec(text);
    if (head)
        return teamLine(head[2] === "message" ? "followup" : head[2], head[1], head[3].trim(), head[4]);
    return null;
}
/** Markdown a reader would not see, on one line each. */
function plain(text) {
    return text.split("\n").map(line => line
        .replace(/^\s*(?:#{1,6}\s+|>\s?|[-*+]\s+|\d+[.)]\s+)/, "")
        .replace(/\[([^\]\n]+)\]\([^)\s]*\)/g, "$1")
        .replace(/(\*\*|__)(.+?)\1/g, "$2")
        .replace(/`([^`\n]+)`/g, "$1")
        .replace(/[ \t　]+/g, " ").trim()).filter(Boolean).join("\n");
}
function firstLine(text) {
    return plain(text).split("\n").find(line => !/^[-=*_|`]{3,}/.test(line)) ?? "";
}
/** The request of a turn in the user's own words. Returns "" when the stored text held only context or an image. */
export function requestText(raw) {
    let text = unwrapPastedContent((raw ?? "").replace(/\r\n?/g, "\n")).replace(LEADING_MEMORY_CONTEXT, "");
    const fromTeam = team(text);
    if (fromTeam !== null)
        return fromTeam;
    for (const [pattern, line] of TEAM_POINTERS)
        if (pattern.test(text))
            return line;
    const goal = CODEX_GOAL.exec(text);
    if (goal)
        return plain(goal[1]) ? "目标 · " + plain(goal[1]).split("\n")[0] : "";
    if (CODEX_CONTINUE.test(text))
        return "继续目标";
    const ask = CODEX_REQUEST.exec(text);
    if (ask)
        text = text.slice(ask.index + ask[0].length);
    else if (CODEX_PREAMBLE.test(text))
        return "";
    const bash = BASH_INPUT.exec(text)?.[1].trim();
    const command = COMMAND_NAME.exec(text)?.[1] || (bash ? "! " + bash.split("\n")[0] : "");
    text = text.replace(COMMAND_NAME, "").replace(BASH_INPUT, "").replace(CONTEXT_BLOCK, "").replace(IMAGE, "");
    const { text: own, annotations } = parseSentAnnotations(text);
    if (annotations.length) {
        const note = annotations[0];
        text = own.trim() || `${note.body.trim()} · ${note.quote.replace(/\s+/g, " ").trim()}`;
    }
    else {
        // A side chat quotes first and asks after a blank line; a quote with no end was clipped before the ask.
        const side = /^\s*引用「[\s\S]*?」\n\n([\s\S]+)$/.exec(text);
        if (side)
            text = side[1];
        else if (/^\s*引用「[^」]*$/.test(text))
            return "";
    }
    text = plain(summarizeUserMessage(text));
    return text || command || "";
}
/** Verbatim evidence must not include the quoted text that requestText may add for display. */
export function userPromptParts(raw) {
    let text = unwrapPastedContent(raw.replace(/\r\n?/g, "\n")).replace(LEADING_MEMORY_CONTEXT, "");
    const goal = CODEX_GOAL.exec(text);
    if (goal)
        return [goal[1]];
    const ask = CODEX_REQUEST.exec(text);
    if (ask)
        text = text.slice(ask.index + ask[0].length);
    else if (CODEX_PREAMBLE.test(text) || CODEX_CONTINUE.test(text))
        return [];
    const { text: own, annotations } = parseSentAnnotations(text.replace(CONTEXT_BLOCK, "\0").replace(IMAGE, "\0"));
    return [own, ...annotations.map(a => a.body)].flatMap(part => parseUserMessageParts(part).flatMap(p => p.kind === "quote" ? [] : p.segments.flatMap(s => s.kind === "text" ? s.text.replace(/引用「[\s\S]*?(?:」(?=\n\n|$)|$)/g, "\0").split("\0") : []))).map(s => s.trim()).filter(Boolean);
}
/** A stored reply as a sentence worth showing, or "". The ledger keeps a reply's last 400 characters,
 *  so a clipped one starts mid-sentence: that piece is dropped, and tables and headings say nothing alone. */
export function replyText(reply) {
    let text = (reply ?? "").replace(/\r\n?/g, "\n");
    if ([...text].length >= 400) {
        const cut = /\n|[。！？!?；;](?!["'”’」』）)])|\.\s/.exec(text);
        text = cut ? text.slice(cut.index + cut[0].length) : "";
    }
    for (const raw of text.split("\n")) {
        if (/^\s*(\||```|[-=*_]{3,}\s*$)/.test(raw))
            continue;
        const heading = /^\s*(#{1,6}\s|\*\*[^*]+\*\*[：:]?\s*$)/.test(raw);
        const line = plain(raw);
        if (heading || !line || /[：:]$/.test(line) || [...line].length < 4)
            continue;
        return line;
    }
    return "";
}
