import { CLI_LIMITS, parseSentAnnotations, parseUserMessageParts, summarizeUserMessage, unwrapPastedContent } from "./cli-agents.ts";
import { redactSecretsInText } from "./redact.ts";
import { looksSecret } from "./secrets.ts";

// What a turn was about, in a line a person reads: the device ledger stores requests this way, and the timeline
// also cleans what older devices stored raw. Wrappers that clients, harnesses and NexAgent teams put around a
// message are not the user's words.

const TEAM_ENVELOPE = /^\s*<!--\s*nexagent-team:([\s\S]*?)(?:-->\s*([\s\S]*))?$/;
const TEAM_HEAD = /^\s*\[NexAgent team\]\s+From\s+([^\s·]+)\s+·\s+([^\s·]+)\s+·\s+([^\n]*)\n*([\s\S]*)$/;
const TEAM_POINTERS: [RegExp, string][] = [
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
export function isTeamPromptText(raw: string): boolean {
  const cleaned = (raw ?? "").replace(/\r\n?/g, "\n").replace(LEADING_MEMORY_CONTEXT, "");
  return TEAM_ENVELOPE.test(cleaned) || TEAM_HEAD.test(cleaned) || TEAM_POINTERS.some(([pattern]) => pattern.test(cleaned));
}
const CONTEXT_BLOCK = /<(persona-context|nexbot-memory-context|system-reminder|environment_context|user_instructions|codex_internal_context|local-command-stdout|local-command-stderr|local-command-caveat|command-message|command-args|ide_[a-z_]+|user-prompt-submit-hook|task-notification|agent-message|cross-session-message|teammate-message|bash-stdout|bash-stderr)\b[^>]*>[\s\S]*?(?:<\/\1>|$)/g;
const COMMAND_NAME = /<command-name>\s*([^<\s]*)\s*<\/command-name>/;
const BASH_INPUT = /<bash-input>([\s\S]*?)(?:<\/bash-input>|$)/;
const IMAGE = /!\[[^\]\n]*\](?:\([^)\s]*\)?)?|<image\b[^>]*>(?:\s*<\/image>)?|\[Image #\d+\]/g;

function jsonString(raw: string) {
  try { return JSON.parse(`"${raw}"`) as string; } catch { return raw.replace(/\\(.)/g, "$1"); }
}
/** The fields of a team card. A clipped digest cut its JSON short, so read what survived field by field. */
function teamMeta(json: string): Record<string, string> {
  try {
    const meta = JSON.parse(json.trim()) as Record<string, unknown>;
    if (meta && typeof meta === "object") return Object.fromEntries(Object.entries(meta).filter(([, v]) => typeof v === "string")) as Record<string, string>;
  } catch { /* clipped */ }
  const meta: Record<string, string> = {};
  for (const key of ["kind", "heading", "subtitle", "brief"]) {
    const found = new RegExp(`"${key}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)`).exec(json);
    if (found) meta[key] = jsonString(found[1]);
  }
  return meta;
}
/** A team message as one line: who sent it, what kind, and its subject or first line. */
function teamLine(kind: string, from: string, subject: string, body: string) {
  const who = from.split(" · ")[0].trim();
  const join = (head: string, tail: string) => tail ? `${head} · ${tail}` : head;
  const first = firstLine(body);
  switch (kind) {
    case "task": return join("接到任务", subject);
    case "followup": case "message": return join("跟进", first || subject.replace(/^跟进要求\s*·\s*/, ""));
    case "report": case "review": case "done": return join(`${who} 汇报`, subject);
    case "question": return join(`${who} 提问`, subject || first);
    case "answer": return join("答复", subject || first);
    case "escalation": return join(`${who} 求助`, subject || first);
    case "nudge": return join("提醒", subject);
    default: return subject || first || who;
  }
}
function team(text: string) {
  const envelope = TEAM_ENVELOPE.exec(text);
  if (envelope) {
    const meta = teamMeta(envelope[1]);
    const head = TEAM_HEAD.exec(envelope[2] ?? "");
    return teamLine(meta.kind ?? head?.[2] ?? "", meta.heading ?? head?.[1] ?? "", (meta.subtitle ?? head?.[3] ?? "").trim(), head?.[4] ?? "");
  }
  const head = TEAM_HEAD.exec(text);
  if (head) return teamLine(head[2] === "message" ? "followup" : head[2], head[1], head[3].trim(), head[4]);
  return null;
}

/** Markdown a reader would not see, on one line each. */
function plain(text: string) {
  return text.split("\n").map(line => line
    .replace(/^\s*(?:#{1,6}\s+|>\s?|[-*+]\s+|\d+[.)]\s+)/, "")
    .replace(/\[([^\]\n]+)\]\([^)\s]*\)/g, "$1")
    .replace(/(\*\*|__)(.+?)\1/g, "$2")
    .replace(/`([^`\n]+)`/g, "$1")
    .replace(/[ \t　]+/g, " ").trim()).filter(Boolean).join("\n");
}
function firstLine(text: string) {
  return plain(text).split("\n").find(line => !/^[-=*_|`]{3,}/.test(line)) ?? "";
}

/** The request of a turn in the user's own words. Returns "" when the stored text held only context or an image. */
export function requestText(raw: string): string {
  let text = unwrapPastedContent((raw ?? "").replace(/\r\n?/g, "\n")).replace(LEADING_MEMORY_CONTEXT, "");
  const fromTeam = team(text);
  if (fromTeam !== null) return fromTeam;
  for (const [pattern, line] of TEAM_POINTERS) if (pattern.test(text)) return line;
  const goal = CODEX_GOAL.exec(text);
  if (goal) return plain(goal[1]) ? "目标 · " + plain(goal[1]).split("\n")[0] : "";
  if (CODEX_CONTINUE.test(text)) return "继续目标";
  const ask = CODEX_REQUEST.exec(text);
  if (ask) text = text.slice(ask.index + ask[0].length);
  else if (CODEX_PREAMBLE.test(text)) return "";
  const bash = BASH_INPUT.exec(text)?.[1].trim();
  const command = COMMAND_NAME.exec(text)?.[1] || (bash ? "! " + bash.split("\n")[0] : "");
  text = text.replace(COMMAND_NAME, "").replace(BASH_INPUT, "").replace(CONTEXT_BLOCK, "").replace(IMAGE, "");
  const { text: own, annotations } = parseSentAnnotations(text);
  if (annotations.length) {
    const note = annotations[0];
    text = own.trim() || `${note.body.trim()} · ${note.quote.replace(/\s+/g, " ").trim()}`;
  } else {
    // A side chat quotes first and asks after a blank line; a quote with no end was clipped before the ask.
    const side = /^\s*引用「[\s\S]*?」\n\n([\s\S]+)$/.exec(text);
    if (side) text = side[1];
    else if (/^\s*引用「[^」]*$/.test(text)) return "";
  }
  text = plain(summarizeUserMessage(text));
  return text || command || "";
}

/** Verbatim evidence must not include the quoted text that requestText may add for display. */
export function userPromptParts(raw: string): string[] {
  let text = unwrapPastedContent(raw.replace(/\r\n?/g, "\n")).replace(LEADING_MEMORY_CONTEXT, "");
  const goal = CODEX_GOAL.exec(text);
  if (goal) return [goal[1]];
  const ask = CODEX_REQUEST.exec(text);
  if (ask) text = text.slice(ask.index + ask[0].length);
  else if (CODEX_PREAMBLE.test(text) || CODEX_CONTINUE.test(text)) return [];
  const { text: own, annotations } = parseSentAnnotations(text.replace(CONTEXT_BLOCK, "\0").replace(IMAGE, "\0"));
  return [own, ...annotations.map(a => a.body)].flatMap(part =>
    parseUserMessageParts(part).flatMap(p => p.kind === "quote" ? [] : p.segments.flatMap(s =>
      s.kind === "text" ? s.text.replace(/引用「[\s\S]*?(?:」(?=\n\n|$)|$)/g, "\0").split("\0") : [])),
  ).map(s => s.trim()).filter(Boolean);
}

/** A stored reply as a sentence worth showing, or "". The ledger keeps a reply's last 400 characters,
 *  so a clipped one starts mid-sentence: that piece is dropped, and tables and headings say nothing alone. */
export function replyText(reply: string): string {
  let text = (reply ?? "").replace(/\r\n?/g, "\n");
  if ([...text].length >= 400) {
    const cut = /\n|[。！？!?；;](?!["'”’」』）)])|\.\s/.exec(text);
    text = cut ? text.slice(cut.index + cut[0].length) : "";
  }
  for (const raw of text.split("\n")) {
    if (/^\s*(\||```|[-=*_]{3,}\s*$)/.test(raw)) continue;
    const heading = /^\s*(#{1,6}\s|\*\*[^*]+\*\*[：:]?\s*$)/.test(raw);
    const line = plain(raw);
    if (heading || !line || /[：:]$/.test(line) || [...line].length < 4) continue;
    return line;
  }
  return "";
}

const LEAD_SENTENCE_SPLIT = /(?<=[。！？；])|(?<=[!?;])(?=\s)/;
const SHORT_BRIEF_MIN_CHARS = 10;
const HOLLOW_REPLY_WORD = "(?:好的|好|收到|明白|了解|知道了|没问题|可以|行|嗯|已完成|完成|已处理|处理完毕|已结束|全部完成|好了|ok|okay|done|completed|sure|got it|understood|sounds good|alright|yes|yep)";
const HOLLOW_REPLY_SENTENCE = new RegExp(`^(?:${HOLLOW_REPLY_WORD}[，,。！!.：:；;\\s]*)+$`, "i");
const HOLLOW_REPLY_OPENER = new RegExp(`^(?:(?:好的|好|收到|明白|了解|知道了|没问题|可以|行|嗯)[，,：:；;！!。\\s]+|(?:已完成|处理完毕|好了)[，,：:；;！!。]\\s*|(?:ok|okay|done|completed|sure|got it|understood|sounds good|alright)[,.:;!\\s]+)`, "i");
const INLINE_CODE_SHELL = /^(?:git|gh|nex|bash|sh|zsh|cmd|powershell|node|python3?|npm|pnpm|yarn|npx|cargo|go|curl|ssh|rm|cd)\s|[\\/]|:=|:\/\/|[|;&]/i;
const HAS_CJK_CHAR = /[\u3400-\u9fff\uf900-\ufaff]/;
const STRIPPED_MARKER = "\uE000";
const PAREN_STRIPPED_ONLY = /[（(]\s*(?:(?:详见|见|参考|来源|地址|链接|路径|see|at|from|via)[：:\s]*)?\uE000(?:\s*[，,、/]\s*\uE000)*\s*[)）]/gi;
const DANGLING_EDGE_MARKER = /^(?:[（([【「『"'\s]*\uE000)|\uE000[。！？!?.,，；;：:）)\]】」』"'\s]*$/;
const DANGLING_MID_MARKER = /(?:指向|位于|详见|参考|来自|配置为|映射到|改为|设为|替换为|写入|读自|处于|运行|执行|调用|打开|访问|查看|在|把|将|对|给|向|往|从|由|用|以|为|是|见|到|通过|经过|根据|按照)\s*\uE000|\uE000\s*(?:的|中|里|内|上|下|前|后|处|时)|\b(?:to|at|in|on|from|for|with|via|by|of|into|onto|as|see|use|run|is|are|was|were)\s+\uE000|\uE000\s+(?:is|are|was|were|has|have|had|in|on|at|of|to|for)\b/i;

const EXACT_SHORT_ERROR_BRIEFS = new Set([
  "出错了",
  "模型不可用",
  "请求被拒",
  "请求限流",
  "请求超时",
  "额度不足",
  "连接失败",
  "服务不可用",
]);

const EXACT_RUNTIME_ZH_ERRORS = new Map<string, string>([
  ["模型服务的额度已用完", "额度不足"],
  ["模型服务额度不足，请检查账户余额或更换模型", "额度不足"],
  ["模型服务拒绝了当前网络，请检查代理", "请求被拒"],
  ["模型服务的密钥无效或没有权限", "请求被拒"],
  ["模型服务鉴权失败，请检查密钥和模型权限", "请求被拒"],
  ["找不到这个模型，请换一个模型", "模型不可用"],
  ["模型服务请求太频繁，被限流了", "请求限流"],
  ["模型服务响应超时", "请求超时"],
  ["模型服务连接超时", "请求超时"],
  ["模型服务暂时不可用", "服务不可用"],
  ["模型服务暂时繁忙，请稍后再试", "服务不可用"],
  ["连接不上模型服务", "连接失败"],
  ["无法连接模型服务", "连接失败"],
]);

const ASCII_ERROR_PREFIXES = [
  "api error",
  "api_error",
  "error:",
  "fatal:",
  "exception:",
  "upstream error",
  "there's an issue with the selected model",
  "theres an issue with the selected model",
  "request rejected",
  "request not allowed",
  "request failed",
  "request timed out",
  "access denied",
  "permission denied",
  "forbidden",
  "unauthorized",
  "authentication error",
  "authentication failed",
  "invalid api key",
  "invalid_api_key",
  "invalid request",
  "invalid model",
  "rate limit",
  "rate_limit",
  "too many requests",
  "quota exceeded",
  "insufficient quota",
  "insufficient balance",
  "overloaded",
  "service unavailable",
  "bad gateway",
  "gateway timeout",
  "internal server error",
  "connection error",
  "connection reset",
  "connection closed",
  "connection refused",
  "connection timed out",
  "fetch failed",
  "stream disconnected",
  "socket hang up",
  "failed to connect",
  "failed to fetch",
  "failed to load model",
  "turn failed",
  "execution error",
  "http 4",
  "http 5",
  "you've hit your",
  "you have hit your",
];

const ASCII_ERROR_SIGNALS = [
  "api error",
  "api_error",
  "overloaded_error",
  "rate_limit_error",
  "authentication_error",
  "invalid_request_error",
  "there's an issue with the selected model",
  "model_not_found",
  "request not allowed",
  "request rejected",
  "econnreset",
  "econnrefused",
  "etimedout",
  "enotfound",
];

const ERROR_HTTP_CODE_RE = /(?:error[:\s]+|http\s+|status[:=\s]+|\()([45]\d\d)\b/i;

const JUNK_ZH_EXACT = new Set([
  "测试",
  "测试一下",
  "测试消息",
  "测试回复",
  "测试口令",
  "连通性测试",
  "回显测试",
  "口令测试",
  "你好",
  "您好",
  "哈喽",
  "嗨",
  "在吗",
  "在的",
  "来了",
]);

const JUNK_ASCII_WORDS = new Set([
  "test",
  "testing",
  "ok",
  "okay",
  "ping",
  "pong",
  "ack",
  "echo",
  "hello",
  "hi",
  "hey",
  "round",
  "mini",
  "smoke",
  "probe",
  "check",
  "yes",
  "no",
]);

function isAscii4xx5xxCode(s: string): boolean {
  if (s.length !== 3) return false;
  const c0 = s.charCodeAt(0);
  const c1 = s.charCodeAt(1);
  const c2 = s.charCodeAt(2);
  return (c0 === 52 || c0 === 53) && c1 >= 48 && c1 <= 57 && c2 >= 48 && c2 <= 57;
}

function isAsciiIdentToken(token: string): boolean {
  if (!token) return false;
  let hasAlnum = false;
  let hasLower = false;
  let hasDigit = false;
  let hasSep = false;
  let hasInternalUpper = false;
  for (let i = 0; i < token.length; i++) {
    const ch = token.charCodeAt(i);
    if (ch >= 65 && ch <= 90) {
      hasAlnum = true;
      if (i > 0) hasInternalUpper = true;
    } else if (ch >= 97 && ch <= 122) {
      hasAlnum = true;
      hasLower = true;
    } else if (ch >= 48 && ch <= 57) {
      hasAlnum = true;
      hasDigit = true;
    } else if (ch === 95 || ch === 45 || ch === 46) {
      hasSep = true;
    } else {
      return false;
    }
  }
  if (!hasAlnum) return false;
  return !hasLower || hasDigit || hasSep || hasInternalUpper;
}

function isZhEchoCommand(core: string): boolean {
  let rest = core;
  if (rest.startsWith("请")) rest = rest.slice(1).trimStart();
  if (rest.startsWith("只") || rest.startsWith("仅")) rest = rest.slice(1).trimStart();
  for (const verb of ["回复", "输出", "返回", "打印"]) {
    if (rest.startsWith(verb)) {
      const arg = rest.slice(verb.length).trim();
      if (!arg || arg.includes(" ")) return false;
      return /^[\x21-\x7e]+$/.test(arg);
    }
  }
  return false;
}

/** Classifies API/model/network error replies into a concise Chinese error label (e.g. "出错了 · 403", "模型不可用").
 * Normal Chinese prose (even when discussing errors) always returns null. */
export function classifyErrorBrief(raw: string): string | null {
  const text = (raw ?? "").replace(/\s+/g, " ").trim();
  if (!text) return null;
  if (EXACT_SHORT_ERROR_BRIEFS.has(text)) return text;
  if (text.startsWith("出错了 · ") && isAscii4xx5xxCode(text.slice("出错了 · ".length))) return text;

  const noPeriod = text.replace(/[。！!]+$/, "");
  const exactZh = EXACT_RUNTIME_ZH_ERRORS.get(noPeriod);
  if (exactZh) return exactZh;
  if (noPeriod.startsWith("模型服务返回 ")) {
    const code = noPeriod.slice("模型服务返回 ".length).trim();
    if (isAscii4xx5xxCode(code)) return `出错了 · ${code}`;
  }

  // Never guess error status from arbitrary Chinese conclusions/prose.
  if (HAS_CJK_CHAR.test(text)) return null;

  const lower = text.toLowerCase();
  const isAsciiError = ASCII_ERROR_PREFIXES.some((p) => lower.startsWith(p))
    || ASCII_ERROR_SIGNALS.some((s) => lower.includes(s));
  if (!isAsciiError) return null;

  if (
    lower.includes("selected model")
    || lower.includes("model_not_found")
    || lower.includes("model not found")
    || lower.includes("model unavailable")
    || lower.includes("model not available")
    || (lower.includes("model") && lower.includes("does not exist"))
  ) {
    return "模型不可用";
  }
  const codeMatch = ERROR_HTTP_CODE_RE.exec(text);
  if (codeMatch && isAscii4xx5xxCode(codeMatch[1])) {
    return `出错了 · ${codeMatch[1]}`;
  }
  if (lower.includes("quota") || lower.includes("credit") || lower.includes("billing") || lower.includes("usage limit") || lower.includes("insufficient")) {
    return "额度不足";
  }
  if (lower.includes("rate limit") || lower.includes("rate_limit") || lower.includes("too many requests")) {
    return "请求限流";
  }
  if (lower.includes("timed out") || lower.includes("timeout") || lower.includes("etimedout")) {
    return "请求超时";
  }
  if (
    lower.includes("rejected")
    || lower.includes("not allowed")
    || lower.includes("forbidden")
    || lower.includes("unauthorized")
    || lower.includes("access denied")
    || lower.includes("permission denied")
    || lower.includes("authentication")
    || lower.includes("api key")
    || lower.includes("api_key")
  ) {
    return "请求被拒";
  }
  if (
    lower.includes("econn")
    || lower.includes("enotfound")
    || lower.includes("fetch failed")
    || lower.includes("connection ")
    || lower.includes("stream disconnected")
    || lower.includes("socket hang up")
  ) {
    return "连接失败";
  }
  if (lower.includes("overloaded") || lower.includes("unavailable") || lower.includes("bad gateway") || lower.includes("internal server")) {
    return "服务不可用";
  }
  return "出错了";
}

/** True when a candidate brief is just a test token, echo command, or single English/ASCII identifier (e.g. "MINI_ROUND2"). */
export function isJunkBriefText(raw: string): boolean {
  const core = (raw ?? "").trim().replace(/[。！？!?.,，；;：:]+$/g, "").trim();
  if (!core) return true;
  if (HOLLOW_REPLY_SENTENCE.test(core)) return true;
  if (/^[\x20-\x7e]+$/.test(core)) {
    const tokens = core.split(/\s+/).filter(Boolean);
    if (tokens.length === 1) {
      const tok = tokens[0]!;
      return tok.length <= 3 || JUNK_ASCII_WORDS.has(tok.toLowerCase()) || isAsciiIdentToken(tok);
    }
    if (tokens.length <= 3 && tokens.every((tok) => JUNK_ASCII_WORDS.has(tok.toLowerCase()) || isAsciiIdentToken(tok))) return true;
    return false;
  }
  return JUNK_ZH_EXACT.has(core) || isZhEchoCommand(core);
}

function joinBriefParts(head: string, tail: string): string {
  if (!head) return tail;
  if (!tail) return head;
  if (/[。！？；]$/.test(head)) return head + tail;
  return `${head} ${tail}`;
}

/** Clips text to at most `limit` UTF-16 code units (matching wire `str()` limits)
 * without splitting a UTF-16 surrogate pair. */
export function clipUtf16WithEllipsis(text: string, limit: number): string {
  if (limit <= 0) return "";
  if (text.length <= limit) return text;
  if (limit === 1) return "…";
  let end = limit - 1;
  const code = text.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  return text.slice(0, end) + "…";
}

function isUnsafeLeadText(raw: string): boolean {
  return looksSecret(raw) || redactSecretsInText(raw) !== raw || /ticket=/i.test(raw);
}

function stripHollowOpeners(text: string): string {
  let rest = text;
  for (let count = 0; count < 8; count += 1) {
    const next = rest.replace(HOLLOW_REPLY_OPENER, "").trim();
    if (next === rest) break;
    rest = next;
  }
  return rest;
}

function isFragmentAfterStripping(rawSentence: string, visibleSentence: string): boolean {
  if (!rawSentence.includes(STRIPPED_MARKER)) return false;
  if (DANGLING_EDGE_MARKER.test(rawSentence) || DANGLING_MID_MARKER.test(rawSentence)) return true;
  if (!/[。！？!?；;]$/.test(visibleSentence)) {
    const count = Array.from(visibleSentence).length;
    if (HAS_CJK_CHAR.test(visibleSentence) ? count < 8 : count < 16) return true;
  }
  return false;
}

/** Extracts the first meaningful sentence (<= limit UTF-16 units) from a full final assistant reply.
 * Skips headings, Markdown tables, fenced/indented code, colon-led intro sentences, dangling
 * fragments left after removing code/URLs, junk tokens, and hollow openers ("好的/收到/已完成").
 * Converts API/model error replies to concise Chinese error labels, and joins the next sentence
 * when the first sentence is shorter than 10 characters. */
export function extractReplyLead(raw: string, limit = CLI_LIMITS.lastSummary): string | undefined {
  const input = (raw ?? "").trim();
  if (!input || isUnsafeLeadText(input)) return undefined;
  const classifiedError = classifyErrorBrief(input);
  if (classifiedError) return clipUtf16WithEllipsis(classifiedError, limit);
  const unfenced = input
    .replace(/\r\n?/g, "\n")
    .replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, "\n");
  let collected = "";
  for (const rawLine of unfenced.split("\n")) {
    const trimmed = rawLine.trim();
    if (!trimmed) continue;
    const structuralBreak =
      /^(?: {4}|\t)/.test(rawLine)
      || /^(?:#{1,6}\s+|\*\*[^*\n]+\*\*[：:]?\s*$|__[^_\n]+__[：:]?\s*$)/.test(trimmed)
      || trimmed.startsWith("|")
      || /^\|?[\s:|-]+\|[\s:|-]*$/.test(trimmed)
      || /^(?:\$ |> |\{|\[\{|at \S+\s*\(|[-=*_]{3,}\s*$)/.test(trimmed);
    if (structuralBreak) {
      if (collected) break;
      continue;
    }
    const lineError = !collected ? classifyErrorBrief(trimmed) : null;
    if (lineError) return clipUtf16WithEllipsis(lineError, limit);
    const cleaned = trimmed
      .replace(/^\s*(?:[-*+•]|\d+[.)、])\s+/, "")
      .replace(/!?\[([^\]\n]*)\]\([^\n)]*\)/g, (_, label: string) => (label.trim() ? label : ` ${STRIPPED_MARKER} `))
      .replace(/`([^`\n]+)`/g, (_, inner: string) => (inner.length <= 40 && !INLINE_CODE_SHELL.test(inner) ? inner : ` ${STRIPPED_MARKER} `))
      .replace(/https?:\/\/[^\s<>()"'「」『』【】（）\u3000-\u9fff\uf900-\ufaff\uff00-\uffef]+/gi, ` ${STRIPPED_MARKER} `)
      .replace(/(?:\/(?:Users|home|private|var|tmp)\/|[A-Za-z]:\\)[^\s<>()"'「」『』【】（）\u3000-\u9fff\uf900-\ufaff\uff00-\uffef]+/g, ` ${STRIPPED_MARKER} `)
      .replace(/\*\*|__|[\u200b-\u200f\u202a-\u202e\u2066-\u2069]/g, "")
      .replace(PAREN_STRIPPED_ONLY, "")
      .replace(/\uE000(?:\s*\uE000)+/g, STRIPPED_MARKER)
      .replace(/\s+/g, " ")
      .replace(/\s+([，。！？；：、）】》])/g, "$1")
      .trim();
    if (!cleaned) continue;
    for (const part of cleaned.split(LEAD_SENTENCE_SPLIT)) {
      const rawSentence = part.trim();
      if (!rawSentence) continue;
      let sentence = rawSentence
        .replace(/\uE000/g, " ")
        .replace(/\s+/g, " ")
        .replace(/\s+([，。！？；：、）】》.,!?])/g, "$1")
        .trim();
      if (!sentence || /[：:]$/.test(sentence) || HOLLOW_REPLY_SENTENCE.test(sentence)) continue;
      if (isFragmentAfterStripping(rawSentence, sentence)) continue;
      const stripped = stripHollowOpeners(sentence);
      if (stripped && !HOLLOW_REPLY_SENTENCE.test(stripped)) sentence = stripped;
      if (/[：:]$/.test(sentence) || isJunkBriefText(sentence)) continue;
      const charCount = Array.from(sentence).length;
      if (!collected && (HAS_CJK_CHAR.test(sentence) ? charCount < 4 : charCount < 6)) continue;
      if (isUnsafeLeadText(sentence)) return collected ? clipUtf16WithEllipsis(collected, limit) : undefined;
      collected = joinBriefParts(collected, sentence);
      if (Array.from(collected).length >= SHORT_BRIEF_MIN_CHARS) {
        return clipUtf16WithEllipsis(collected, limit);
      }
    }
  }
  return collected ? clipUtf16WithEllipsis(collected, limit) : undefined;
}
