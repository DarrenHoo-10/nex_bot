import { statSync } from "node:fs";
import { open, type FileHandle } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import type { CodexInputBlock } from "../codex-delivery.ts";
import { emptyCodexTitle } from "./codex-title.ts";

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

function cellWidth(text: string): number {
  let cells = 0;
  for (const ch of text) {
    if (/^[\u1100-\u115f\u2e80-\u303e\u3041-\u3096\u30a1-\u30ff\u3400-\u9fff\uac00-\ud7a3\uf900-\ufaff\uff01-\uff60\uffe0-\uffe6]$/u.test(ch)) cells += 2;
    else cells += 1;
  }
  return cells;
}

function wrappedAtMargin(previous: string, next: string, cols: number): boolean {
  if (cols <= 0) return false;
  const prevWidth = cellWidth(previous);
  const firstChar = Array.from(next)[0] ?? "";
  if (prevWidth >= cols || (prevWidth === cols - 1 && cellWidth(firstChar) === 2)) return true;
  // Codex's ratatui status line word-wraps at whitespace and path separators.
  const firstToken = next.match(/^\S+/)?.[0] ?? "";
  if (!firstToken) return false;
  const gap = /[\\/]$/.test(previous) ? 0 : 1;
  return prevWidth + gap + cellWidth(firstToken) > cols;
}

function idleStatus(rows: string[], cols: number): boolean {
  if (rows.length > 1 && SESSION_FOOTER.test(rows[rows.length - 1])) rows = rows.slice(0, -1);
  if (!rows.length || rows.length > 4) return false;
  for (let i = 1; i < rows.length; i++) {
    const previous = rows[i - 1];
    const next = rows[i].trimStart();
    // A wrapped status continues at the right margin (including word wrap) or across a field separator.
    // A second status header can be the real footer below a status-looking draft.
    if (!rows[i].startsWith("  ") || IDLE_STATUS.test(next)) return false;
    const afterSeparator = previous.endsWith(" ·") && /^(?:[a-f\d]{8}$|NexAgent(?:\s|$)|~(?:[/\\]|$)|\/|[A-Za-z]:[/\\])/i.test(next);
    if (!wrappedAtMargin(previous, next, cols) && !next.startsWith("· ") && !afterSeparator) return false;
  }
  return IDLE_STATUS.test(rows.map((line) => line.trimStart()).join(" "));
}

interface ComposerTarget { cwd: string; nativeId: string }

/** On a phone even the path and the thread suffix may each span multiple rows.
 * Only a complete match against the bound terminal can replace the margin checks. */
function managedStatus(rows: string[], target: ComposerTarget): boolean {
  if (!target.cwd || !target.nativeId || !rows.length || rows.length > 20 || rows.some(row => !row.startsWith("  "))) return false;
  const compact = (s: string) => s.replace(/\s+/g, "");
  const status = rows.map(row => row.trimStart()).join(" ");
  const separator = status.indexOf("·");
  if (separator < 0 || !/^(?:gpt-|o[1-9]|codex-)[\w.:-]*(?:\s+(?:none|minimal|low|medium|high|xhigh|max|fast))*$/i.test(status.slice(0, separator).trim())) return false;
  return compact(status.slice(separator)) === compact(`·${target.cwd}·${emptyCodexTitle(target.nativeId)}`);
}

function composerFooter(footer: string[], cols: number, target?: ComposerTarget): boolean {
  const last = footer.pop();
  if (!last) return false;
  const withoutBadge = last.replace(WARNING_BADGE, "");
  if (withoutBadge) footer.push(withoutBadge);
  const shortcuts = SHORTCUTS.test(footer.at(-1)?.trimStart() ?? "");
  if (shortcuts) footer.pop();
  return footer.length ? idleStatus(footer, cols) || (!!target && managedStatus(footer, target)) : shortcuts;
}

type ComposerCheck = { frame: string } | { frame: null; reason: CodexInputBlock };

export function inspectCodexComposer(screen: string, cols: number, mode: "idle" | "working" = "idle", target?: ComposerTarget): ComposerCheck {
  const lines = screen.split(/\r?\n/).map((line) => line.trimEnd()).filter(Boolean);
  // A chevron inside an indented draft continuation is not a second input box.
  const box = lines.findLastIndex((line) => line.startsWith("›"));
  const bottom = lines.slice(-12).join("\n");
  if (SELECTION.test(bottom)) return { frame: null, reason: "selection" };
  if (DIALOG.test(bottom) || (box >= 0 && lines.slice(box + 1).some(line => /^\s*\d+[.)]\s/.test(line)))) return { frame: null, reason: "dialog" };
  if (mode === "idle" && /esc to interrupt/i.test(bottom)) return { frame: null, reason: "working" };
  if (box < 0) return { frame: null, reason: "unrecognized" };
  // A chevron in scrollback without a live footer is not evidence of a draft.
  const status = lines.slice(box + 1);
  if (!EMPTY_COMPOSER.test(lines[box])) {
    // Wrapped draft lines precede the footer. Only use its suffix to classify a refusal.
    for (let i = Math.max(0, status.length - (target ? 22 : 6)); i < status.length; i++) {
      if (composerFooter(status.slice(i), cols, target)) return { frame: null, reason: "draft" };
    }
    return { frame: null, reason: "footer" };
  }
  if (!composerFooter(status, cols, target)) return { frame: null, reason: "footer" };
  // Hint visibility and the warning count can change while the input stays untouched.
  return { frame: [lines[box], ...status].join("\n") };
}

export function codexEmptyComposer(screen: string, cols: number, mode: "idle" | "working" = "idle"): string | null {
  return inspectCodexComposer(screen, cols, mode).frame;
}

// Only join a physical wrap when the preceding row fills the terminal. Ambiguous
// cell widths (tabs, combining sequences, emoji) cannot establish a wrap.
function reachesMargin(row: string, cols: number): boolean {
  let cells = 2;
  for (const ch of row.slice(2)) {
    if (/^[ -~]$/.test(ch)) cells++;
    else if (/^[\u3000-\u303e\u3041-\u3096\u30a1-\u30ff\u3400-\u9fff\uac00-\ud7a3\uff01-\uff60]$/u.test(ch)) cells += 2;
    else return false;
  }
  return cells === cols;
}

/** PasteBurst can leave the submitted Enter as a trailing newline. All other
 * user content, including blank lines and indentation, must still be present. */
export function codexComposerContainsDraft(screen: string, cols: number, text: string, mode: "idle" | "working" = "idle", target?: ComposerTarget): boolean {
  const expected = text.replace(/\r\n/g, "\n").replace(/\n+$/, "");
  if (!expected.trim() || !Number.isInteger(cols) || cols <= 2) return false;
  const lines = screen.trimEnd().split(/\r?\n/);
  const box = lines.findLastIndex((line) => line.startsWith("›"));
  if (box < 0 || !lines[box].startsWith("› ") || EMPTY_COMPOSER.test(lines[box])) return false;
  const bottom = lines.filter(line => line.trim()).slice(-12).join("\n");
  if (SELECTION.test(bottom) || DIALOG.test(bottom) || (mode === "idle" && /esc to interrupt/i.test(bottom))) return false;

  let end = Math.max(box + 1, lines.length - (target ? 22 : 6));
  while (end < lines.length && !composerFooter(lines.slice(end).map(line => line.trimEnd()), cols, target)) end++;
  if (end === lines.length || lines.slice(end).some(line => /^\s*\d+[.)]\s/.test(line))) return false;
  while (end > box + 1 && (lines[end - 1] === "" || lines[end - 1] === "  ")) end--;

  let offset = 0;
  for (let i = box; i < end; i++) {
    const row = lines[i];
    if (i > box) {
      if (row && !row.startsWith("  ")) return false;
      if (expected[offset] === "\n") offset++;
      else if (row.length <= 2 || !reachesMargin(lines[i - 1], cols)) return false;
    }
    const content = row.slice(2);
    if (!expected.startsWith(content, offset)) return false;
    offset += content.length;
  }
  return offset === expected.length;
}

/** A read-only receipt on the exact rollout discovered for the native id. Hold
 * the same file open across submission: old records, a replacement file, an
 * assistant echo and a terminal draft are not evidence of this send. */
export async function codexReceipt(file: string | null | undefined, expectedThread?: string, expectedTurn?: string) {
  if (!file) return null;
  let handle: FileHandle | undefined;
  try {
    handle = await open(file, "r");
    const { size: start, dev, ino } = await handle.stat();
    const rollout = handle;
    let pos = start;
    let cleanEof = false;
    let malformed = false;
    let partial: Buffer = Buffer.alloc(0);
    let settled: "confirmed" | "turn_changed" | null = null;
    const chunk = Buffer.allocUnsafe(64 * 1024);
    const poll = async (text: string, until: number, activeThread?: string): Promise<"confirmed" | "turn_changed" | "timeout"> => {
      if (settled) return settled;
      // This is a receipt, not another history reader. An unexpectedly large
      // or unrecognised record yields unconfirmed; never send a second time.
      cleanEof = false;
      for (;;) {
        if (pos - start >= 4 * 1024 * 1024) return "turn_changed";
        const { bytesRead } = await rollout.read(chunk, 0, chunk.length, pos);
        if (!bytesRead) {
          if (Date.now() >= until) {
            cleanEof = !malformed && !partial.length;
            return "timeout";
          }
          await delay(Math.min(150, Math.max(1, until - Date.now())));
          continue;
        }
        pos += bytesRead;
        const data = Buffer.concat([partial, chunk.subarray(0, bytesRead)]);
        const end = data.lastIndexOf(10);
        if (end >= 0) for (const line of data.toString("utf8", 0, end).split("\n")) {
          const match = matchesCodexInput(line, text, expectedThread ?? activeThread, !!activeThread, expectedTurn);
          if (match === "malformed") {
            malformed = true;
            continue;
          }
          if (match === "turn_changed") {
            settled = "turn_changed";
            return "turn_changed";
          }
          if (match) {
            // Ignore replacement files, truncation and gaps that could hide another turn.
            const current = statSync(file, { throwIfNoEntry: false });
            if (malformed || !current || current.dev !== dev || current.ino !== ino || current.size < pos) {
              settled = "turn_changed";
              return "turn_changed";
            }
            settled = "confirmed";
            return "confirmed";
          }
        }
        partial = data.subarray(end + 1);
        if (Date.now() >= until) return "timeout";
      }
    };
    return {
      close: () => rollout.close(),
      /** Stronger than unchangedAtEof: even a newly started turn without
       * user-message content rules out retrying an idle submission. */
      unchangedSinceSubmit(): boolean {
        if (settled || pos !== start) return false;
        const current = statSync(file, { throwIfNoEntry: false });
        return !!current && current.dev === dev && current.ino === ino && current.size === start;
      },
      // The final key guard must not yield between checking for new records and writing.
      unchangedAtEof(): boolean {
        if (settled || !cleanEof) return false;
        const current = statSync(file, { throwIfNoEntry: false });
        return !!current && current.dev === dev && current.ino === ino && current.size === pos;
      },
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

function matchesCodexInput(line: string, text: string, thread: string | undefined, steer: boolean, expectedTurn?: string): boolean | "turn_changed" | "malformed" {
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
    if (steer && expectedTurn && payload.turn_id && payload.turn_id !== expectedTurn) return "turn_changed";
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
    const received = content.replace(/\r\n/g, "\n");
    const expected = text.replace(/\r\n/g, "\n");
    // The TUI may consume the final line break of a structured answer.
    if (expected.startsWith("<send_user_message_question_reply>\n") && received + "\n" === expected) return true;
    return received === expected || received === `${expected}\n` ? true : "turn_changed";
  } catch {
    return "malformed";
  }
}
