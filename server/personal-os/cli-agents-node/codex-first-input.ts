import { open, type FileHandle } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";

// The focused menu option also starts with ›. Accept an *empty composer*, not a
// generic chevron, banner, status, or previously painted prompt in scrollback.
const EMPTY_COMPOSER = /^›(?:\s+(?:Explain this codebase|Summarize recent commits|Implement \{feature\}|Find and fix a bug in @filename|Improve documentation in @filename|Write tests for @filename|Run \/review on my current changes|Use \/skills to list available skills|Ask Codex to do anything|Ask a follow-up question|Message Codex))?$/i;
const IDLE_STATUS = /^(?:\d{1,3}% (?:context )?left\b|(?:gpt-|o[1-9]\b|codex-)[\w.:-]*(?:\s+[^·]*)?\s+·\s+\S)/i;
const SHORTCUTS = /^(?:← for agents\s*·\s*)?\? for shortcuts$/i;
const WARNING_BADGE = /(?:^|\s+)⚠\s*\d+ warnings?\s*·\s*f2 to view$/i;
const DIALOG = /(?:^|\n)\s*(?:›\s*)?\d+[.)]\s|press enter to (?:continue|confirm)|enter to confirm|enter continue\s*·\s*esc back|esc to cancel|do you trust|trust this folder|folder access|agent command center|update available/i;

function idleStatus(rows: string[], cols: number): boolean {
  if (!rows.length || rows.length > 4) return false;
  for (let i = 1; i < rows.length; i++) {
    const previous = rows[i - 1];
    const next = rows[i].trimStart();
    // A wrapped status continues at the right margin or across a field separator.
    // A second status header can be the real footer below a status-looking draft.
    if (!rows[i].startsWith("  ") || IDLE_STATUS.test(next)) return false;
    if (previous.length !== cols && !next.startsWith("· ") && !(previous.endsWith(" ·") && /^(?:[a-f\d]{8}$|~(?:[/\\]|$)|\/|[A-Za-z]:[/\\])/i.test(next))) return false;
  }
  return IDLE_STATUS.test(rows.map((line) => line.trimStart()).join(" "));
}

export function codexEmptyComposer(screen: string, cols: number, mode: "idle" | "working" = "idle"): string | null {
  const lines = screen.split(/\r?\n/).map((line) => line.trimEnd()).filter(Boolean);
  // A chevron inside an indented draft continuation is not a second input box.
  const box = lines.findLastIndex((line) => line.startsWith("›"));
  const bottom = lines.slice(-12).join("\n");
  if (box < 0 || !EMPTY_COMPOSER.test(lines[box]) || DIALOG.test(bottom) || (mode === "idle" && /esc to interrupt/i.test(bottom))) return null;

  const footer = lines.slice(box + 1);
  const last = footer.pop();
  if (!last) return null;
  const withoutBadge = last.replace(WARNING_BADGE, "");
  if (withoutBadge) footer.push(withoutBadge);
  const shortcuts = SHORTCUTS.test(footer.at(-1)?.trimStart() ?? "");
  if (shortcuts) footer.pop();

  // Only known footer rows may follow an empty box. Never skip intervening text:
  // a multiline draft can itself start with the placeholder or contain a status line.
  if (footer.length ? !idleStatus(footer, cols) : !shortcuts) return null;
  return lines.slice(box).join("\n");
}

/** A read-only receipt on the exact rollout discovered for the native id. Hold
 * the same file open across submission: old records, a replacement file, an
 * assistant echo and a terminal draft are not evidence of this send. */
export async function codexReceipt(file: string | null | undefined) {
  if (!file) return null;
  let handle: FileHandle | undefined;
  try {
    handle = await open(file, "r");
    const start = (await handle.stat()).size;
    const rollout = handle;
    return {
      close: () => rollout.close(),
      async confirmed(text: string, until: number, activeThread?: string): Promise<boolean> {
        let pos = start;
        let partial: Buffer = Buffer.alloc(0);
        const chunk = Buffer.allocUnsafe(64 * 1024);
        // This is a receipt, not another history reader. An unexpectedly large
        // or unrecognised record yields unconfirmed; never send a second time.
        while (Date.now() < until && pos - start < 4 * 1024 * 1024) {
          const { bytesRead } = await rollout.read(chunk, 0, chunk.length, pos);
          if (!bytesRead) {
            await delay(Math.min(150, Math.max(1, until - Date.now())));
            continue;
          }
          pos += bytesRead;
          const data = Buffer.concat([partial, chunk.subarray(0, bytesRead)]);
          const end = data.lastIndexOf(10);
          if (end >= 0) for (const line of data.toString("utf8", 0, end).split("\n")) {
            const match = matchesCodexInput(line, text, activeThread);
            if (match === "turn_changed") return false;
            if (match) return true;
          }
          partial = data.subarray(end + 1);
        }
        return false;
      },
    };
  } catch {
    await handle?.close().catch(() => {});
    return null;
  }
}

function matchesCodexInput(line: string, text: string, activeThread?: string): boolean | "turn_changed" {
  try {
    const { type, payload } = JSON.parse(line);
    if (type !== "event_msg") return false;
    if (activeThread) {
      if (payload?.thread_id && payload.thread_id !== activeThread) return false;
      // A new ordinary turn carrying identical text is not a receipt for guidance into the old one.
      if (["task_started", "turn_started", "task_complete", "turn_complete", "turn_aborted"].includes(payload?.type)) return "turn_changed";
    }
    const item = payload?.item;
    const content = payload?.type === "user_message" ? payload.message
      : payload?.type === "item_completed" && item?.type === "UserMessage" && Array.isArray(item.content)
        ? item.content.filter((part: { type?: string } | null) => part?.type?.toLowerCase() === "text").map((part: { text?: string }) => part.text).join("\n") : undefined;
    return typeof content === "string" && content.replace(/\r\n/g, "\n") === text.replace(/\r\n/g, "\n");
  } catch {
    return false;
  }
}
