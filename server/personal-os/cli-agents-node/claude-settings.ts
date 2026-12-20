import { open, stat } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import { stripVTControlCharacters } from "node:util";
import { CLI_EFFORTS, parseClaudeSettings, type ClaudeSessionSettings } from "../../../shared/cli-agents.ts";
import { emptyClaudePrompt } from "./native-compact.ts";
import { parsePromptScreen } from "./screen-prompts.ts";

export function legacyClaudeSettings(text: string): ClaudeSessionSettings | null {
  const match = /^\/(model|effort)[ \t]+(\S+)$/u.exec(text.trim());
  return match ? parseClaudeSettings({ [match[1]]: match[2] }) : null;
}

const flat = (s: string) => s.trim().replace(/\s+/gu, " ");

// Enter can save the machine default. The binding changes with the selected slot.
export function effortPickerKey(screen: string): "s" | "enter" | undefined {
  const lines = screen.trimEnd().split(/\r?\n/u).slice(-32).map(line => line.trim());
  const title = lines.lastIndexOf("Effort");
  if (title < 0) return;
  const footer = lines.findLastIndex(line => line.startsWith("←/→"));
  if (footer <= title) return;
  const hint = flat(lines.slice(footer).join(" "));
  const match = /^←\/→ (?:to )?adjust · (?:(s) (?:to )?use this session only · enter (?:to )?save|enter (?:to )?(?:use this session only|confirm)) · esc(?:ape)? (?:to )?cancel$/iu.exec(hint);
  return match ? (match[1] ? "s" : "enter") : undefined;
}

function settingOutput(output: string, effort?: string): boolean {
  const text = flat(stripVTControlCharacters(output));
  if (!effort) return /^Set model to \S/iu.test(text);
  return !/CLAUDE_CODE_EFFORT_LEVEL=|not applied|overrides/iu.test(text) &&
    /^Set effort level to (\w+)\b/iu.exec(text)?.[1]?.toLowerCase() === effort;
}

function screenReceipt(screen: string, command: string, effort?: string): boolean {
  const lines = screen.trimEnd().split(/\r?\n/u);
  const box = lines.findLastIndex(line => /^\s*[❯>](?:\s|$)/u.test(line));
  const echo = lines.slice(0, box).findLastIndex(line => /^\s*[❯>]\s+/u.test(line));
  if (echo < 0 || flat(lines[echo].replace(/^\s*[❯>]\s+/u, "")) !== command) return false;
  const output = lines.slice(echo + 1, box).join("\n").trim();
  return settingOutput(output.replace(/^⎿\s*/u, ""), effort) || Boolean(effort &&
    !/overrides|CLAUDE_CODE_EFFORT_LEVEL=|cancelled|not applied/iu.test(output) &&
    /^\s*[○◐●◉◈]\s+(\w+)\s+·\s+\/effort\s*$/mu.exec(output)?.[1] === effort);
}

// Only the command's own, newly appended local output counts; not assistant text or an earlier run.
export async function settingTranscript(file: string | undefined, nativeId: string, command: string, effort?: string) {
  const start = file && await stat(file).catch(() => undefined);
  if (!file || !start) return async () => false;
  let offset = start.size;
  let matched = false;
  return async () => {
    const handle = await open(file, "r").catch(() => undefined);
    if (!handle) return false;
    try {
      const current = await handle.stat();
      const bytes = current.size - offset;
      if (current.dev !== start.dev || current.ino !== start.ino || bytes <= 0 || bytes > 512 * 1024) return false;
      const buffer = Buffer.alloc(bytes);
      const { bytesRead } = await handle.read(buffer, 0, bytes, offset);
      const end = buffer.subarray(0, bytesRead).lastIndexOf(10) + 1;
      offset += end;
      for (const line of buffer.toString("utf8", 0, end).split("\n")) {
        if (!line) continue;
        let row;
        try { row = JSON.parse(line); } catch { continue; }
        if (!row || row.isSidechain || (row.sessionId && row.sessionId !== nativeId)) continue;
        const text = row.type === "system" && row.subtype === "local_command" ? row.content : row.type === "user" ? row.message?.content : null;
        if (typeof text !== "string") continue;
        const name = /<command-name>([^<]+)<\/command-name>/u.exec(text)?.[1];
        if (name) {
          const args = /<command-args>([^<]*)<\/command-args>/u.exec(text)?.[1] ?? "";
          matched = `${name} ${args}`.trim() === command;
        } else if (matched && text.startsWith("<local-command-std")) {
          matched = false;
          if (text.startsWith("<local-command-stdout>") && settingOutput(text.slice("<local-command-stdout>".length), effort)) return true;
        }
      }
      return false;
    } finally { await handle.close(); }
  };
}

interface ClaudeFrame { text: string; idle: boolean }
export function readyForClaudeInput(frame: ClaudeFrame): boolean {
  return frame.idle && emptyClaudePrompt(frame.text) && !parsePromptScreen(frame.text);
}

interface SettingControl {
  inspect(): Promise<ClaudeFrame>;
  press(keys: string[], expected: string): Promise<void>;
  submit(command: string): Promise<string>;
  transcript?: string;
  nativeId: string;
  deadline: number;
}

export async function applyClaudeSetting(control: SettingControl, change: { model: string } | { effort: string }): Promise<boolean> {
  const effort = "effort" in change ? change.effort : undefined;
  const command = "model" in change ? `/model ${change.model}` : "/effort";
  const receipt = await settingTranscript(control.transcript, control.nativeId, command, effort);
  const before = await control.submit(command);
  const end = Math.min(control.deadline, Date.now() + 6500);
  let picked = !effort;
  let confirmed = false;
  let finished = false;
  try {
    while (Date.now() < end) {
      await delay(100);
      const frame = await control.inspect();
      const screen = frame.text;
      const prompt = parsePromptScreen(screen);
      if (!effort && /^\s*Select model\s*$/mu.test(screen) && /enter to confirm.*esc to exit\s*$/iu.test(screen)) {
        await control.press(["esc"], screen);
        return false;
      }
      if (prompt) {
        if (!prompt.settingConfirm || !picked || !prompt.allow ||
            !prompt.question.toLowerCase().startsWith(effort ? "change effort" : "switch model")) return false;
        if (confirmed) continue;
        await control.press(prompt.allow.keys, screen);
        confirmed = true;
        continue;
      }
      if (effort && !picked && effortPickerKey(screen)) {
        const slots = screen.slice(screen.lastIndexOf("Effort")).split(/\r?\n/u)
          .map(line => line.trim().toLowerCase().split(/\s+/u)).find(words => words[0] === "low" && words.includes("high"));
        const levels = slots ?? CLI_EFFORTS.claude;
        const slot = levels.indexOf(effort);
        if (slot < 0 || levels.length > CLI_EFFORTS.claude.length + 1) return false;
        await control.press([...Array<string>(levels.length + 1).fill("left"), ...Array<string>(slot).fill("right")], screen);
        await delay(180);
        const adjusted = await control.inspect();
        const key = effortPickerKey(adjusted.text);
        if (!key || parsePromptScreen(adjusted.text)) return false;
        await control.press([key], adjusted.text);
        picked = true;
        continue;
      }
      if (!picked || !readyForClaudeInput(frame)) continue;
      const freshOutput = screen !== before && screenReceipt(screen, command, effort) && !screenReceipt(before, command, effort);
      if (freshOutput || await receipt().catch(() => false)) {
        finished = true;
        return true;
      }
      const echo = screen.lastIndexOf(command);
      if (echo >= 0 && screen !== before && /Invalid model|Unknown model|not available|not found|CLAUDE_CODE_EFFORT_LEVEL=|Not applied:|Couldn't set effort level/iu.test(screen.slice(echo))) return false;
    }
    return false;
  } finally {
    if (!finished && effort) {
      const frame = await control.inspect().catch(() => undefined);
      if (frame && effortPickerKey(frame.text) && !parsePromptScreen(frame.text)) await control.press(["esc"], frame.text);
    }
  }
}
