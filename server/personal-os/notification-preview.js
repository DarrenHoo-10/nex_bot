import { summarizeUserMessage } from "../../shared/cli-agents.ts";
import { hasSecretMatch, looksSecret } from "../../shared/secrets.ts";
const HOLLOW_LINE = /^(?:已?完成|已处理|处理完毕|已结束|全部完成|好了|好的|ok|done|completed)(?:[。！!.，,：:\s]*)$/i;
const CONCLUSION_CUE = /^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)(?:[：:]|$)/i;
const INLINE_CONCLUSION_CUE = /(?:[。！？；]\s*|[!?;]\s+)(?=(?:结论|最终结果|处理结果|总结|summary|result|conclusion)[：:])/gi;
const BARE_CONCLUSION_LABEL = /^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)[：:]?$/i;
const TITLE_LEAD_IN = /^(?:我想让你|请帮我|麻烦帮我|麻烦你帮我|请您帮我|帮我|请你|请您)(?:看(?:一下|看|下)|查(?:一下|看|下)|检查(?:一下)?|处理(?:一下)?|分析(?:一下)?|弄(?:一下)?|做(?:一下)?)?[，,：:\s]*/;
const TITLE_SENTENCE_END = /[？。！；]|[?!;](?=\s)/g;
const FENCE_LINE = /^([ \t]*)(`{3,}|~{3,})([^\r\n]*)$/;
const CHOPPED_FENCE_HEAD = /^[ \t]*(?:`{1,2}|~{1,2})[A-Za-z0-9_+#.-]*[ \t]*$/;
export function clipPreview(text, limit) {
    const chars = Array.from(text.slice(0, 2 * limit + 2));
    return chars.length > limit ? chars.slice(0, limit - 1).join("") + "…" : text;
}
/** Strips the generated first-line heading from `job-report` / `routine-report` messages so previews don't repeat titles. */
export function stripReportHeading(value) {
    return value.replace(/^(?:后台任务|定时任务)「[^」\n]*」\r?\n/, "");
}
function stepFenceState(state, line) {
    const match = FENCE_LINE.exec(line);
    if (!match)
        return { next: state, isFence: false };
    const indent = match[1];
    const marker = match[2];
    const char = marker[0];
    const count = marker.length;
    const info = match[3].trim();
    // CommonMark: backtick info strings cannot contain backticks (single-line ```code```).
    if (char === "`" && info.includes("`"))
        return { next: state, isFence: true };
    if (state) {
        // Only a bare closing fence with <=3 leading spaces, same char, and >= opening length closes a block.
        if (!info && /^ {0,3}$/.test(indent) && char === state.char && count >= state.count) {
            return { next: null, isFence: true };
        }
        return { next: state, isFence: true };
    }
    return { next: { char, count }, isFence: true };
}
function trimTruncatedHead(value) {
    const rawLines = value.split(/\r?\n/);
    const fenceChars = new Set();
    for (const line of rawLines) {
        const match = FENCE_LINE.exec(line);
        if (match)
            fenceChars.add(match[2][0]);
    }
    if (fenceChars.size > 0) {
        // Position 0 of a tail-sliced excerpt may start outside OR inside an already-open fence.
        // Simulate all plausible initial fence states and keep only non-head lines proven to be
        // outside fenced code under every state; withhold anything indeterminate.
        const states = [null];
        for (const char of fenceChars)
            states.push({ char, count: 3 });
        const safeLines = [];
        for (let i = 0; i < rawLines.length; i++) {
            const line = rawLines[i];
            let anyFence = false;
            let allProse = true;
            for (let s = 0; s < states.length; s++) {
                const stepped = stepFenceState(states[s], line);
                states[s] = stepped.next;
                if (stepped.isFence)
                    anyFence = true;
                if (stepped.isFence || stepped.next !== null)
                    allProse = false;
            }
            // Line 0 may be mid-sentence or a chopped code/fence line; never emit line 0 directly.
            if (i > 0 && !anyFence && allProse) {
                safeLines.push(line);
            }
        }
        return safeLines.join("\n").trim();
    }
    // No fence lines in the excerpt. Guard against a head-chopped opening fence like "``sh" on line 0.
    if (CHOPPED_FENCE_HEAD.test(rawLines[0]))
        return "";
    if (rawLines.length > 1) {
        const afterFirstLine = rawLines.slice(1).join("\n");
        if (afterFirstLine.trim())
            return afterFirstLine;
    }
    // Single-line (or trailing blank lines) truncated tail: only keep prose after a complete sentence boundary.
    const endMatch = /[。！？；]\s*|[!?;]\s+/.exec(rawLines[0]);
    if (endMatch) {
        const after = rawLines[0].slice(endMatch.index + endMatch[0].length).trim();
        if (Array.from(after).length >= 8)
            return after;
    }
    return "";
}
// Extract only the final answer's prose. Never turn tool input, terminal output
// or a URL target into a lock-screen preview. Redact before cutting a line.
export function notificationText(vault, value, question = false, options) {
    if (!value)
        return "";
    try {
        const entries = vault.allMaskEntries();
        const sensitive = (text) => hasSecretMatch(text, entries) || looksSecret(text) ||
            /(?:验证码|校验码|动态口令)\D{0,8}\d{4,8}/.test(text) ||
            /(?:bearer\s+\S+|(?:token|secret|验证码|口令|密码|密钥|passw(?:or)?d|api[_ -]?key)\s*[:=：]\s*\S+|\b(?:gh[pousr]_|github_pat_|AKIA|xox[baprs]-)\w+)/i.test(text);
        if (sensitive(value))
            return "";
        const source = options?.truncatedHead ? trimTruncatedHead(value) : value;
        if (!source)
            return "";
        const cleanedLines = source.replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, " ")
            .replace(/!?\[([^\]\n]*)\]\([^\n)]*\)/g, "$1")
            .replace(/`[^`\n]*`/g, " ").replace(/https?:\/\/\S+/gi, " ")
            .split(/\r?\n/)
            .filter(line => !/^(?: {4}|\t|\s*(?:\$ |>|\{|\[\{|at \S+\s*\(|[-*_]{3,}\s*$|\|?[\s:|-]+\|[\s:|-]*$))/.test(line));
        const proseLines = cleanedLines.filter(line => !/^\s*\|.*\|\s*$/.test(line));
        const rawLines = proseLines.length ? proseLines : cleanedLines;
        const lines = rawLines
            .map(line => line.replace(/^\s*(?:#{1,6}\s+|[-*+]\s+|\d+\.\s+)/, "")
            .replace(/\*\*|__|[\u200b-\u200f\u202a-\u202e\u2066-\u2069]/g, "")
            .replace(/(?:\/(?:Users|home|private|var|tmp)\/|[A-Za-z]:\\)\S+/g, "…")
            .replace(/\s+/g, " ")
            .replace(/\s+([，。！？；：、）】》])/g, "$1")
            .trim()).filter(Boolean);
        if (!lines.length)
            return "";
        // Removing Markdown or invisible characters can reassemble a secret anywhere in the cleaned text.
        const joinedCleaned = lines.join("\n");
        if (joinedCleaned !== value && sensitive(joinedCleaned))
            return "";
        let selected;
        if (question) {
            selected = lines[lines.length - 1];
        }
        else {
            let conclusion = -1;
            for (let i = lines.length - 1; i >= 0; i--) {
                if (CONCLUSION_CUE.test(lines[i])) {
                    conclusion = i;
                    break;
                }
            }
            if (conclusion >= 0) {
                const head = lines[conclusion];
                const rawTail = lines.slice(conclusion + 1);
                const nonHollowTail = rawTail.filter(line => !HOLLOW_LINE.test(line));
                const tail = nonHollowTail.length ? nonHollowTail : (options?.skipHollow ? [] : rawTail);
                if (BARE_CONCLUSION_LABEL.test(head)) {
                    if (!tail.length) {
                        if (options?.skipHollow)
                            return "";
                        selected = head;
                    }
                    else if (nonHollowTail.length) {
                        selected = `${head.replace(/[：:]$/, "")}：${tail.join(" ")}`;
                    }
                    else {
                        selected = [head, ...tail].join(" ");
                    }
                }
                else {
                    selected = [head, ...tail].join(" ");
                }
            }
            else {
                const meaningful = lines.filter(line => !HOLLOW_LINE.test(line));
                if (!meaningful.length) {
                    if (options?.skipHollow)
                        return "";
                    selected = lines.join(" ");
                }
                else {
                    selected = meaningful.join(" ");
                }
                if (Array.from(selected).length > 140) {
                    let lastCueStart = -1;
                    for (const match of selected.matchAll(INLINE_CONCLUSION_CUE)) {
                        lastCueStart = (match.index ?? 0) + match[0].length;
                    }
                    if (lastCueStart >= 0)
                        selected = selected.slice(lastCueStart).trim();
                }
            }
        }
        if (selected !== value && selected !== joinedCleaned && sensitive(selected))
            return "";
        const chars = Array.from(selected);
        if (chars.length <= 140)
            return selected;
        const head = chars.slice(0, 140).join("");
        const stop = Math.max(head.lastIndexOf("。"), head.lastIndexOf("！"), head.lastIndexOf("？"));
        if (stop >= 0 && Array.from(head.slice(0, stop + 1)).length >= 60) {
            return head.slice(0, stop + 1);
        }
        return clipPreview(selected, 140);
    }
    catch {
        return "";
    }
}
export function formatBotTitle(clean, botNameRaw, subjectRaw) {
    const safeLabel = (raw, limit, fallback = "") => {
        const value = typeof raw === "string" ? clean(raw) : "";
        return value ? clipPreview(value, limit) : fallback;
    };
    const botName = safeLabel(botNameRaw, 18, "助手");
    const subject = safeLabel(subjectRaw, 28);
    if (!subject || subject === botName)
        return botName;
    return clipPreview(`${botName} · ${subject}`, 48);
}
export function mobileSessionTitle(title, clean) {
    const raw = summarizeUserMessage(title);
    if (!raw.trim() || !clean(raw))
        return "Agent 会话";
    const firstLine = raw.split(/\r?\n/).map(line => clean(line)).find(Boolean) ?? "";
    if (!firstLine)
        return "Agent 会话";
    const stripped = firstLine.replace(TITLE_LEAD_IN, "").trim();
    const chosen = Array.from(stripped).length >= 4 ? stripped : firstLine;
    for (const match of chosen.matchAll(TITLE_SENTENCE_END)) {
        const end = (match.index ?? 0) + match[0].length;
        const prefix = chosen.slice(0, end);
        const len = Array.from(prefix).length;
        if (len > 28)
            break;
        if (len >= 8)
            return prefix;
    }
    const chars = Array.from(chosen);
    if (chars.length <= 28)
        return chosen;
    return clipPreview(chosen, 28);
}
/**
 * Resolves a safe, sanitized device display name for iOS lock-screen / Notification Center subtitles.
 * Omits technical IDs, paths, URLs, emails, IPs, FQDNs, or secret-bearing names rather than leaking them.
 */
export function mobileDeviceSubtitle(rawName, clean, deviceId) {
    if (typeof rawName !== "string")
        return undefined;
    const raw = rawName.trim();
    if (!raw)
        return undefined;
    if (/[/\\:]/.test(raw))
        return undefined;
    for (let i = 0; i < raw.length; i++) {
        const code = raw.charCodeAt(i);
        if (code < 0x20 || code === 0x7f)
            return undefined;
    }
    if (/\S+@\S+\.\S+/.test(raw))
        return undefined;
    if (/\b(?:\d{1,3}\.){3}\d{1,3}\b/.test(raw))
        return undefined;
    const withoutLocal = raw.replace(/\.local$/i, "").trim();
    if (!withoutLocal)
        return undefined;
    if (/^(?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,}$/.test(withoutLocal))
        return undefined;
    if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(withoutLocal))
        return undefined;
    if (/^[0-9a-f]{12,}$/i.test(withoutLocal))
        return undefined;
    if (/^(?:dev|device|node|inst|session|sess|machine|host|client)[_-][0-9a-f-]{6,}$/i.test(withoutLocal))
        return undefined;
    if (deviceId && raw === deviceId && /^[A-Za-z0-9_-]{12,}$/.test(raw) && /\d/.test(raw))
        return undefined;
    const cleaned = clean(withoutLocal).trim();
    if (!cleaned || cleaned === "…")
        return undefined;
    return clipPreview(cleaned, 32);
}
export const approvalLabels = new Map([
    ["bash", "执行终端命令"], ["shell", "执行终端命令"], ["device.exec", "执行终端命令"],
    ["apply_patch", "修改文件"], ["edit", "编辑文件"], ["write", "写入文件"], ["read", "读取文件"],
    ["permissions", "额外权限"], ["device.read", "读取设备文件"], ["device.list", "查看设备目录"],
    ["device.computer", "操作电脑界面"], ["device.phone", "操作安卓手机"],
    ["connector.call", "调用连接器"], ["plan.propose", "确认方案"],
    ["agent.delegate", "联系其他 Agent"], ["agent.create", "创建新的 Agent"], ["agent.update", "修改助手资料"],
    ["memory.write", "写入长期记忆"], ["memory.forget", "清理相关记忆"],
    ["secret.delete", "删除密钥"], ["user.avatar", "修改账号头像"],
]);
const ERROR_REASON_CUE = /^(?:出错|错误|失败|异常)[：:]|(?:未完成|未能|出错|失败|异常|中断|超时|不足|无效|拒绝|断开|过期|受限|无法)/;
export function formatApprovalLine(toolName, summary = "", allowRawTool = true) {
    const key = toolName.toLowerCase();
    if (key === "plan.propose")
        return clipPreview(summary ? `确认方案：${summary}` : "方案已整理好，可以开始吗？", 140);
    const label = approvalLabels.get(key);
    if (label) {
        return clipPreview(summary ? `允许${label}：${summary}` : `需要${label}，允许吗？`, 140);
    }
    if (allowRawTool && toolName) {
        return clipPreview(summary ? `允许使用 ${toolName}：${summary}` : `需要使用 ${toolName}，允许吗？`, 140);
    }
    return clipPreview(summary ? `需要你确认：${summary}` : "有一项操作待你批准", 140);
}
export function formatErrorLine(preview, fallback = "运行出错") {
    if (!preview)
        return fallback;
    return ERROR_REASON_CUE.test(preview) ? preview : clipPreview(`出错：${preview}`, 140);
}
export function requestPreview(card, clean) {
    if (card.secret || card.kind.startsWith("secret-"))
        return card.kind === "secret-fill" ? "请填写密钥" : "允许使用密钥吗？";
    if (card.kind === "question")
        return clean(card.questions?.[0]?.question || card.summary) || "有个问题等你确认";
    const label = approvalLabels.get(card.tool.toLowerCase());
    const tool = label ? card.tool : (/^[\w.-]{1,36}$/.test(card.tool) ? clean(card.tool) : "");
    // Never copy shell snippets or arguments out of an approval card.
    const shell = /^(?:bash|shell|exec_command|terminal|powershell|command|device\.exec)$/i.test(card.tool);
    const reason = card.tool === "shell" ? card.detail?.match(/(?:^|\n)原因：([^\n]+)$/)?.[1] : undefined;
    const description = shell ? reason ?? "" : card.summary;
    const summary = /(?:[|;&`]|^\s*(?:sudo|git|ssh|curl|rm|npm|python\d*)\s)/i.test(description) ? "" : clean(description);
    return formatApprovalLine(tool, summary);
}
