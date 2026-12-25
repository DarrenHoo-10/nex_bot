import { redactSecretsInText } from "../../../shared/redact.ts";
import { looksSecret } from "../../../shared/secrets.ts";

// Bot-authored text can legitimately contain commands and filenames.
export function dispatchText(value: string, max: number) {
  const clean = redactSecretsInText(value).replace(/\s+/gu, " ").trim();
  return looksSecret(clean) ? "已隐藏" : Array.from(clean).slice(0, max).join("");
}

/** Drop code, links, paths and shell commands from untrusted worker reports and activity. */
export function plainLine(raw?: string, title = false): string {
  if (!raw) return "";
  // Match the entire credential before either the input or display cutoff.
  if (looksSecret(raw) || redactSecretsInText(raw) !== raw) return "已隐藏";
  const text = raw.slice(0, 4000)
    .replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, " ")
    .replace(/`[^`\n]*(?:`|$)/gm, " ")
    .replace(/!?\[([^\]\n]*)\]\([^)\n]*\)/g, "$1")
    .replace(/<[^>\n]+>/g, " ")
    .replace(/^\s*(?:#{1,6}|>+|[-+*]|\d+[.)])\s+/gm, "")
    .replace(/^\s*(?:[$%] |PS [^>]*>).*$/gmi, "")
    .replace(/\b(?:git|nex|bash|sh|zsh|cmd|powershell|node|python3?|npm|pnpm|yarn|npx|bun|cargo|go|tsc|vitest|oxlint|make|curl|sudo|cd|ls|cat|rg|grep|rm|echo|ssh|xcodebuild|swift|gradlew)\s+[^，。；！？\n]*/gi, " ")
    .replace(/[^\s，。；、！？（）【】"'<>]+/g, word => /[\\/]/.test(word) ? " " : word)
    .replace(/(?:^|\s)--?[\w-]+(?:=\S+)?/g, " ")
    .replace(/[*_~#`>|[\]]|（\s*）|\(\s*\)/g, "")
    .split(/[。！？\r\n]+/);
  for (const part of text) {
    const line = part.replace(/[\s\p{Cc}]+/gu, " ").trim();
    if (!line || /^[\p{P}]/u.test(line) || /\s[,，；;、：:！!?？.]|\p{P}\s*\p{P}/u.test(line)) continue;
    const clipped = Array.from(line).slice(0, 60).join("").replace(/[\p{P}\s]+$/u, "");
    if ((clipped.match(/[\p{L}\p{N}]/gu)?.length ?? 0) >= (title ? 1 : 3)) return clipped;
  }
  return "";
}

// One folder of an absolute path, in any script. A space only counts inside a name such as "Program Files".
const NAME = String.raw`[^\s\\/:*?"'<>|\x60，。；、！？（）【】]`;
const WORD = String.raw`[^\s\\/:*?"'<>|\x60，。；、！？（）【】.]`;
const FOLDER = `(?:${NAME}+|${WORD}+(?: [A-Za-z0-9(]${WORD}*)+)`;
const ABSOLUTE = new RegExp(String.raw`(?:(?<![A-Za-z])[A-Za-z]:[\\/]+|\\\\|~[\\/]|(?<![\p{L}\p{N}_.@+\-/\\])/)(?:${FOLDER}[\\/]+)*(${NAME}*)`, "gu");
const RELATIVE = /(?:\.{1,2}[\\/])*(?:[\w.@+-]+[\\/])+([\w.@+-]*)/g;
const INLINE_COMMAND = /`\s*(?:[$%>] ?)?(?:git|gh|nex|bash|sh|zsh|cmd|powershell|pwsh|node|python3?|pip3?|npm|pnpm|yarn|npx|bun|cargo|go|tsc|vitest|oxlint|make|curl|wget|sudo|cd|ls|cat|rg|grep|rm|cp|mv|echo|ssh|scp|docker|kubectl|xcodebuild|swift|\.?[\\/]?gradlew)(?:\.exe)?\s[^`\n]*`/gi;
// Only names that are never ordinary words, and only with arguments: "git 仓库已同步" is a sentence.
const BARE_COMMAND = /\b(?:git|gh|npm|pnpm|npx|yarn|pip3?|curl|wget|sudo|ssh|scp|xcodebuild|kubectl|nex(?=[ \t]+(?:start|send|report|decide|done|status|inbox|task|secret|memory|kb|todo)\b))(?:[ \t]+[\x21-\x7e]+)+/g;

/** Prose also uses slashes: 9/10, 2026/12/23, iOS/Android, feat/login. */
function relativeName(match: string, name: string): string {
  const parts = match.split(/[\\/]/);
  if (/^\.{1,2}[\\/]/.test(match) || !name || /\.[A-Za-z][A-Za-z0-9]{0,9}$/.test(name)) return name;
  return parts.length === 2 || parts.every(part => /^\d+$/.test(part)) || parts.every(part => /[A-Z]/.test(part)) ? match : name;
}

/** A conclusion as others may read it: whole, but without code blocks, commands, folders, session keys and record IDs. Links stay. */
export function publicProse(raw: string): string {
  const links: string[] = [];
  return raw
    .replace(/\uE000/g, "")
    .replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, "")
    .replace(/https?:\/\/[^\s)\]>"'，。；、）】]+/g, link => `\uE000${links.push(link) - 1}\uE000`)
    .replace(/^[ \t]*(?:[$%] |PS [^>\n]*>).*$/gm, "")
    .replace(INLINE_COMMAND, "")
    .replace(/\b[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}(?::(?:claude|codex|agy|zcode):[\w-]+)?/gi, "")
    .replace(/\b(?:claude|codex|agy|zcode):[\w-]{8,}/gi, "")
    .replace(/\bfile:\/{2,3}(?=[A-Za-z]:)/gi, "").replace(/\bfile:\/{2,}/gi, "/")
    .replace(BARE_COMMAND, "")
    // Keep a file's own name; the folders say where it lives on the owner's computer.
    .replace(ABSOLUTE, (match, name: string) => /^\/[^\\/]*$/.test(match) ? "" : name)
    .replace(RELATIVE, relativeName)
    .replace(/``/g, "").replace(/（\s*）|\(\s*\)/g, "")
    .replace(/\uE000(\d+)\uE000/g, (_, index) => links[Number(index)])
    .replace(/[ \t]+$/gm, "").replace(/\n{3,}/g, "\n\n").trim();
}
