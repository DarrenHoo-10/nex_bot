import { open, type FileHandle } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import type { CodexInputBlock } from "../codex-delivery.ts";

// The focused menu option also starts with ›. Accept an *empty composer*, not a
// generic chevron, banner, status, or previously painted prompt in scrollback.
const EMPTY_COMPOSER = /^›(?:\s+(?:Explain this codebase|Summarize recent commits|Implement \{feature\}|Find and fix a bug in @filename|Improve documentation in @filename|Write tests for @filename|Run \/review on my current changes|Use \/skills to list available skills|Ask Codex to do anything|Ask a follow-up question|Message Codex))?$/i;
const IDLE_STATUS = /^(?:\d{1,3}% (?:context )?left\b|(?:gpt-|o[1-9]\b|codex-)[\w.:-]*(?:\s+[^·]*)?\s+·\s+\S)/i;
const SESSION_FOOTER = /^  NexAgent .+ · [0-9a-f]{8}$/i;
const SHORTCUTS = /^(?:← for agents\s*·\s*)?\? for shortcuts$/i;
const WARNING_BADGE = /(?:^|\s+)⚠\s*\d+ warnings?\s*·\s*f2 to view$/i;
// A numbered list in the last answer is not a picker. A focused option,
// explicit modal action or an overlay is still a veto even above a stale box.
const DIALOG = /^\s*›\s*\d+[.)]\s|press enter to (?:continue|confirm)|enter to confirm|enter confirm\s*·\s*esc skip|enter continue\s*·\s*esc back|esc to cancel|esc dismiss & close|do you trust|trust this folder|folder access|agent command center|update available/im;
const SELECTION = /^\s*(?:text selection|selection mode|selecting text)\b|esc to (?:exit|clear) selection|(?:ctrl\+c|enter) to copy\b/im;

function idleStatus(rows: string[], cols: number): boolean {
  if (rows.length > 1 && SESSION_FOOTER.test(rows[rows.length - 1])) rows = rows.slice(0, -1);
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

type ComposerCheck = { frame: string } | { frame: null; reason: CodexInputBlock };

export function inspectCodexComposer(screen: string, cols: number, mode: "idle" | "working" = "idle"): ComposerCheck {
  const lines = screen.split(/\r?\n/).map((line) => line.trimEnd()).filter(Boolean);
  // A chevron inside an indented draft continuation is not a second input box.
  const box = lines.findLastIndex((line) => line.startsWith("›"));
  const bottom = lines.slice(-12).join("\n");
  if (SELECTION.test(bottom)) return { frame: null, reason: "selection" };
  if (DIALOG.test(bottom) || (box >= 0 && lines.slice(box + 1).some(line => /^\s*\d+[.)]\s/.test(line)))) return { frame: null, reason: "dialog" };
  if (mode === "idle" && /esc to interrupt/i.test(bottom)) return { frame: null, reason: "working" };
  if (box < 0) return { frame: null, reason: "unrecognized" };
  if (!EMPTY_COMPOSER.test(lines[box])) return { frame: null, reason: "draft" };

  const footer = lines.slice(box + 1);
  const last = footer.pop();
  if (!last) return { frame: null, reason: "unrecognized" };
  const withoutBadge = last.replace(WARNING_BADGE, "");
  if (withoutBadge) footer.push(withoutBadge);
  const shortcuts = SHORTCUTS.test(footer.at(-1)?.trimStart() ?? "");
  if (shortcuts) footer.pop();

  // Only known footer rows may follow an empty box. Never skip intervening text:
  // a multiline draft can itself start with the placeholder or contain a status line.
  if (footer.length ? !idleStatus(footer, cols) : !shortcuts) return { frame: null, reason: "unrecognized" };
  return { frame: lines.slice(box).join("\n") };
}

export function codexEmptyComposer(screen: string, cols: number, mode: "idle" | "working" = "idle"): string | null {
  return inspectCodexComposer(screen, cols, mode).frame;
}

/** Confirms that the live Codex composer still holds the exact prompt we just pasted
 * (e.g. when Windows ConPTY + Codex PasteBurst turns the trailing Enter into a newline),
 * with no dialog, selection mode, or foreign draft present. */
export function codexComposerContainsDraft(screen: string, cols: number, text: string, mode: "idle" | "working" = "idle"): boolean {
  const lines = screen.split(/\r?\n/).map((line) => line.trimEnd());
  while (lines.at(-1) === "") lines.pop();
  const box = lines.findLastIndex((line) => line.startsWith("›"));
  const bottom = lines.slice(-12).join("\n");
  if (SELECTION.test(bottom)) return false;
  if (DIALOG.test(bottom)) return false;
  if (mode === "idle" && /esc to interrupt/i.test(bottom)) return false;
  if (box < 0 || EMPTY_COMPOSER.test(lines[box])) return false;

  const isShortcuts = (line: string) => SHORTCUTS.test(line.replace(WARNING_BADGE, "").trimStart());
  const isStatusHeader = (line: string) => IDLE_STATUS.test(line.replace(WARNING_BADGE, "").trimStart());

  const tailStart = Math.max(box + 1, lines.length - 5);
  let footerAnchor = -1;
  for (let i = lines.length - 1; i >= tailStart; i--) {
    if (isShortcuts(lines[i]) || isStatusHeader(lines[i])) {
      footerAnchor = i;
      break;
    }
  }
  if (footerAnchor < 0) return false;

  let footerStart = footerAnchor;
  if (isShortcuts(lines[footerAnchor])) {
    const statusLimit = Math.max(box + 1, footerAnchor - 4);
    for (let start = footerAnchor - 1; start >= statusLimit; start--) {
      if (isStatusHeader(lines[start])) {
        footerStart = start;
        break;
      }
    }
  }

  // A status-like line inside a longer draft must not hide the rest of the input.
  const footer = lines.slice(footerStart).map(line => line.replace(WARNING_BADGE, "")).filter(Boolean);
  if (isShortcuts(footer.at(-1) ?? "")) footer.pop();
  if (footer.length && !idleStatus(footer, cols)) return false;
  const draftLines = lines.slice(box, footerStart);
  const target = text.replace(/\r\n?/g, "\n").trimEnd();
  if (!target.trim()) return false;
  let draft = draftLines[0].replace(/^› ?/, "");
  for (let i = 1; i < draftLines.length; i++) {
    const line = draftLines[i];
    if (line && !line.startsWith("  ")) return false;
    // Only a continuation at the right margin can stand for a soft wrap.
    const wrap = cols > 0 && draftLines[i - 1].length === cols && target[draft.length] !== "\n";
    draft += (wrap ? "" : "\n") + line.slice(2);
  }
  return draft.trimEnd() === target;
}

/** A read-only receipt on the exact rollout discovered for the native id. Hold
 * the same file open across submission: old records, a replacement file, an
 * assistant echo and a terminal draft are not evidence of this send. */
export async function codexReceipt(file: string | null | undefined, expectedThread?: string) {
  if (!file) return null;
  let handle: FileHandle | undefined;
  try {
    handle = await open(file, "r");
    const start = (await handle.stat()).size;
    const rollout = handle;
    let pos = start;
    let partial: Buffer = Buffer.alloc(0);
    let settled: "confirmed" | "turn_changed" | null = null;
    const chunk = Buffer.allocUnsafe(64 * 1024);
    const poll = async (text: string, until: number, activeThread?: string): Promise<"confirmed" | "turn_changed" | "timeout"> => {
      if (settled) return settled;
      // This is a receipt, not another history reader. An unexpectedly large
      // or unrecognised record yields unconfirmed; never send a second time.
      for (;;) {
        if (pos - start >= 4 * 1024 * 1024) return "turn_changed";
        const { bytesRead } = await rollout.read(chunk, 0, chunk.length, pos);
        if (!bytesRead) {
          if (Date.now() >= until) return "timeout";
          await delay(Math.min(150, Math.max(1, until - Date.now())));
          continue;
        }
        pos += bytesRead;
        const data = Buffer.concat([partial, chunk.subarray(0, bytesRead)]);
        const end = data.lastIndexOf(10);
        if (end >= 0) for (const line of data.toString("utf8", 0, end).split("\n")) {
          const match = matchesCodexInput(line, text, expectedThread ?? activeThread, !!activeThread);
          if (match === "turn_changed") {
            settled = "turn_changed";
            return "turn_changed";
          }
          if (match) {
            settled = "confirmed";
            return "confirmed";
          }
        }
        partial = data.subarray(end + 1);
      }
    };
    return {
      close: () => rollout.close(),
      poll,
      async confirmed(text: string, until: number, activeThread?: string): Promise<boolean> {
        return (await poll(text, until, activeThread)) === "confirmed";
      },
    };
  } catch {
    await handle?.close().catch(() => {});
    return null;
  }
}

function matchesCodexInput(line: string, text: string, thread: string | undefined, steer: boolean): boolean | "turn_changed" {
  try {
    const { type, payload } = JSON.parse(line);
    if (type !== "event_msg") return false;
    if (thread && payload?.thread_id && payload.thread_id !== thread) return "turn_changed";
    // Never borrow an identical message from a later turn or another user input.
    // An ordinary send can open a turn; a steer must stay in the current one.
    if (["task_complete", "turn_complete", "turn_aborted", "thread_rolled_back"].includes(payload?.type) ||
        (steer && ["task_started", "turn_started"].includes(payload?.type))) return "turn_changed";
    const item = payload?.item;
    const completed = payload?.type === "item_completed" && item?.type === "UserMessage";
    if (!completed && payload?.type !== "user_message") return false;
    let content = completed ? item.content : payload.message;
    if (completed && Array.isArray(content)) {
      const parts: string[] = [];
      for (const part of content) {
        if (typeof part?.type !== "string" || !/^(?:input_)?text$/i.test(part.type) || typeof part.text !== "string") return "turn_changed";
        parts.push(part.text);
      }
      content = parts.join("\n");
    }
    if (typeof content !== "string") return "turn_changed";
    return content.replace(/\r\n/g, "\n").trimEnd() === text.replace(/\r\n/g, "\n").trimEnd() ? true : "turn_changed";
  } catch {
    return false;
  }
}
