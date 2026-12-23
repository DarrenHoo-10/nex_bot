import { open, stat } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import { stripVTControlCharacters } from "node:util";
import { CLI_EFFORTS, parseClaudeSettings } from "../../../shared/cli-agents.ts";
import { emptyClaudePrompt } from "./native-compact.ts";
import { parsePromptScreen } from "./screen-prompts.ts";
export function legacyClaudeSettings(text) {
    const match = /^\/(model|effort)[ \t]+(\S+)$/u.exec(text.trim());
    return match ? parseClaudeSettings({ [match[1]]: match[2] }) : null;
}
const flat = (s) => s.trim().replace(/\s+/gu, " ");
// Enter can save the machine default. The binding changes with the selected slot.
export function effortPickerKey(screen) {
    const lines = screen.trimEnd().split(/\r?\n/u).slice(-32).map(line => line.trim());
    const title = lines.lastIndexOf("Effort");
    if (title < 0)
        return;
    const footer = lines.findLastIndex(line => line.startsWith("←/→"));
    if (footer <= title)
        return;
    const hint = flat(lines.slice(footer).join(" "));
    const match = /^←\/→ (?:to )?adjust · (?:(s) (?:to )?use this session only · enter (?:to )?save|enter (?:to )?(?:use this session only|confirm)) · esc(?:ape)? (?:to )?cancel$/iu.exec(hint);
    return match ? (match[1] ? "s" : "enter") : undefined;
}
/** The levels on the slider, left to right. A wide terminal puts the Ultracode switch ("tab to toggle") on the same row. */
function effortSlots(screen) {
    const row = screen.slice(screen.lastIndexOf("Effort")).split(/\r?\n/u)
        .map(line => line.trim().toLowerCase().split(/\s+/u)).find(words => words[0] === "low" && words.includes("high"));
    if (!row)
        return CLI_EFFORTS.claude;
    const end = row.findIndex(word => !CLI_EFFORTS.claude.includes(word));
    return end < 0 ? row : row.slice(0, end);
}
function settingOutput(output, effort) {
    const text = flat(stripVTControlCharacters(output));
    if (!effort)
        return /^Set model to \S/iu.test(text);
    return !/CLAUDE_CODE_EFFORT_LEVEL=|not applied|overrides/iu.test(text) &&
        /^Set effort level to (\w+)\b/iu.exec(text)?.[1]?.toLowerCase() === effort;
}
function screenReceipt(screen, command, effort) {
    const lines = screen.trimEnd().split(/\r?\n/u);
    const box = lines.findLastIndex(line => /^\s*[❯>](?:\s|$)/u.test(line));
    const echo = lines.slice(0, box).findLastIndex(line => /^\s*[❯>]\s+/u.test(line));
    if (echo < 0 || flat(lines[echo].replace(/^\s*[❯>]\s+/u, "")) !== command)
        return false;
    const output = lines.slice(echo + 1, box).join("\n").trim();
    return settingOutput(output.replace(/^⎿\s*/u, ""), effort) || Boolean(effort &&
        !/overrides|CLAUDE_CODE_EFFORT_LEVEL=|cancelled|not applied/iu.test(output) &&
        /^\s*[○◐●◉◈]\s+(\w+)\s+·\s+\/effort\s*$/mu.exec(output)?.[1] === effort);
}
// Only the command's own, newly appended local output counts; not assistant text or an earlier run.
export async function settingTranscript(file, nativeId, command, effort) {
    const start = file && await stat(file).catch(() => undefined);
    if (!file || !start)
        return async () => false;
    let offset = start.size;
    let matched = false;
    return async () => {
        const handle = await open(file, "r").catch(() => undefined);
        if (!handle)
            return false;
        try {
            const current = await handle.stat();
            const bytes = current.size - offset;
            if (current.dev !== start.dev || current.ino !== start.ino || bytes <= 0 || bytes > 512 * 1024)
                return false;
            const buffer = Buffer.alloc(bytes);
            const { bytesRead } = await handle.read(buffer, 0, bytes, offset);
            const end = buffer.subarray(0, bytesRead).lastIndexOf(10) + 1;
            offset += end;
            for (const line of buffer.toString("utf8", 0, end).split("\n")) {
                if (!line)
                    continue;
                let row;
                try {
                    row = JSON.parse(line);
                }
                catch {
                    continue;
                }
                if (!row || row.isSidechain || (row.sessionId && row.sessionId !== nativeId))
                    continue;
                const text = row.type === "system" && row.subtype === "local_command" ? row.content : row.type === "user" ? row.message?.content : null;
                if (typeof text !== "string")
                    continue;
                const name = /<command-name>([^<]+)<\/command-name>/u.exec(text)?.[1];
                if (name) {
                    const args = /<command-args>([^<]*)<\/command-args>/u.exec(text)?.[1] ?? "";
                    matched = `${name} ${args}`.trim() === command;
                }
                else if (matched && text.startsWith("<local-command-std")) {
                    matched = false;
                    if (text.startsWith("<local-command-stdout>") && settingOutput(text.slice("<local-command-stdout>".length), effort))
                        return true;
                }
            }
            return false;
        }
        finally {
            await handle.close();
        }
    };
}
export function readyForClaudeInput(frame) {
    return frame.idle && emptyClaudePrompt(frame.text) && !parsePromptScreen(frame.text);
}
export async function applyClaudeSetting(control, change) {
    const effort = "effort" in change ? change.effort : undefined;
    const command = "model" in change ? `/model ${change.model}` : "/effort";
    const receipt = await settingTranscript(control.transcript, control.nativeId, command, effort);
    const { before, reply, release } = await control.submit(command);
    // herdr-core answers a send once a turn starts, and only after 5 s when none does. The screen tells much sooner.
    let end = control.deadline;
    let refused;
    reply.then(() => { end = Math.min(end, Date.now() + 6500); }, error => { refused = { error }; });
    let picked = !effort;
    let confirmed = false;
    let finished = false;
    try {
        while (Date.now() < end) {
            await delay(100);
            if (refused)
                throw refused.error;
            const frame = await control.inspect();
            const screen = frame.text;
            const prompt = parsePromptScreen(screen);
            if (!effort && /^\s*Select model\s*$/mu.test(screen) && /enter to confirm.*esc to exit\s*$/iu.test(screen)) {
                await control.press(["esc"], screen);
                return false;
            }
            if (prompt) {
                if (!prompt.settingConfirm || !picked || !prompt.allow ||
                    !prompt.question.toLowerCase().startsWith(effort ? "change effort" : "switch model"))
                    return false;
                if (confirmed)
                    continue;
                confirmed = await control.press(prompt.allow.keys, screen);
                continue;
            }
            if (effort && !picked && effortPickerKey(screen)) {
                const levels = effortSlots(screen);
                const slot = levels.indexOf(effort);
                if (slot < 0)
                    return false;
                if (!await control.press([...Array(levels.length + 1).fill("left"), ...Array(slot).fill("right")], screen))
                    continue;
                await delay(180);
                const adjusted = await control.inspect();
                const key = effortPickerKey(adjusted.text);
                if (!key || parsePromptScreen(adjusted.text))
                    return false;
                picked = await control.press([key], adjusted.text);
                continue;
            }
            if (!picked || !readyForClaudeInput(frame))
                continue;
            const freshOutput = screen !== before && screenReceipt(screen, command, effort) && !screenReceipt(before, command, effort);
            if (freshOutput || await receipt().catch(() => false)) {
                finished = true;
                return true;
            }
            const echo = screen.lastIndexOf(command);
            if (echo >= 0 && screen !== before && /Invalid model|Unknown model|not available|not found|model not changed|CLAUDE_CODE_EFFORT_LEVEL=|Not applied:|Couldn't set effort level/iu.test(screen.slice(echo)))
                return false;
        }
        return false;
    }
    finally {
        // Also takes back a command that is still held behind someone's typing.
        release();
        if (!finished && effort) {
            for (let attempt = 0; attempt < 3; attempt++) {
                const frame = await control.inspect().catch(() => undefined);
                if (!frame || !effortPickerKey(frame.text) || parsePromptScreen(frame.text) || await control.press(["esc"], frame.text))
                    break;
            }
        }
    }
}
