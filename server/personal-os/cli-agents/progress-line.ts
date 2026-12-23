/** A status line may come from an untrusted report. Drop code, links, paths and shell commands
 * before clipping, including when the fallback is the Bot's own task title. */
export function plainLine(raw?: string, title = false): string {
  if (!raw) return "";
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

/** A conclusion as others may read it: whole, but without code blocks, folders, session keys and record IDs. Links stay. */
export function publicProse(raw: string): string {
  const links: string[] = [];
  return raw
    .replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, "")
    .replace(/https?:\/\/[^\s)\]>"'，。；、）】]+/g, link => `\uE000${links.push(link) - 1}\uE000`)
    .replace(/\b[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}(?::(?:claude|codex|agy|zcode):[\w-]+)?/gi, "")
    .replace(/\b(?:claude|codex|agy|zcode):[\w-]{8,}/gi, "")
    // Keep a file's own name; the folders say where it lives on the owner's computer.
    .replace(/(?:[A-Za-z]:)?(?:~|\.{1,2})?[\\/]?(?:[\w.@+-]+[\\/])+([\w.@+-]*)/g, (match, name: string) => /^\d+(?:[\\/]\d+)+$/.test(match) ? match : name)
    .replace(/(^|[\s`（(：:])[\\/][\w.@+-]+/g, "$1")
    .replace(/``/g, "").replace(/（\s*）|\(\s*\)/g, "")
    .replace(/\uE000(\d+)\uE000/g, (_, index) => links[Number(index)])
    .replace(/[ \t]+$/gm, "").replace(/\n{3,}/g, "\n\n").trim();
}
