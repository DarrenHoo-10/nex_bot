// Approval dialogs read off the screen of a nex_bot terminal: the fallback for
// a prompt no hook or daemon reported. This includes Codex startup dialogs
// that appear before any turn starts. Surface them as `cli.request` cards.
//
// The dialogs it knows (captured from the real CLIs on Windows 11, Claude Code
// 2.1.331; the Codex wording follows its TUI and is matched loosely):
//
//    Read file
//    Read(C:\Users\me\AppData\Local\Temp\x.png)
//    Do you want to proceed?
//    ❯ 1. Yes
//      2. Yes, allow reading from /c/Users/me/AppData/Local/Temp during this session
//      3. No
//
//    Would you like to run the following command?
//    $ git init probe
//    › 1. Yes, proceed (y)
//      2. Yes, and don't ask again for this command (p)
//      3. No, and tell Codex what to do differently (esc)
//
// A menu without a yes/no pair needs a selection cursor and confirmation footer.
// Only send keys while the same dialog is still on the screen.
import { createHash, randomUUID } from "node:crypto";
import { CLI_LIMITS, SUMMARY_MAX, type CliEngine, type CliRequestQuestion, type CliSessionRef, type DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { clipUnits } from "./items.ts";

export const TERMINAL_PROMPT_TOOL = "TerminalPrompt";

export interface ScreenOption {
  /** the number shown before the label (empty for unnumbered cursor menus) */
  number: string;
  label: string;
  /** the key that picks it: the hotkey in parentheses when the dialog shows one, else the number or "enter" */
  key: string;
  /** exact key sequence sent to herdr-core (e.g. ["2"] for tool dialogs, ["down", "enter"] for startup dialogs) */
  keys: string[];
}

export interface ScreenPrompt {
  mode: "permission" | "choice";
  trust?: boolean;
  /** Claude's cache-loss confirmation after `/effort` or `/model` (never a tool permission). */
  settingConfirm?: boolean;
  title: string;
  /** what the dialog shows between its title and the question */
  body: string[];
  question: string;
  options: ScreenOption[];
  allow?: ScreenOption;
  /** allows this kind of call for the rest of the session, when the dialog offers it */
  always?: ScreenOption;
  deny?: ScreenOption;
  /** the same dialog reads the same */
  fingerprint: string;
}

const OPTION_RE = /^\s*(?:[❯›>▶►→*]\s*)?(\d{1,2})[.)]\s+(.+?)\s*$/u;
const RULE_RE = /^[\s─━═╌┄┈╍┅┉\-_~·•]+$/u;
const BOX_EDGE_RE = /^[\s│┃|╭╮╰╯┌┐└┘]+|[\s│┃|╭╮╰╯┌┐└┘]+$/gu;
const YES_RE = /^(?:(?:yes|allow|approve|proceed|run|trust|continue|enable)\b|(?:是|允许|同意|确定|继续|信任)(?=[\s，,。.:：(（]|$))/iu;
const NO_RE = /^(?:(?:no|deny|reject|decline|cancel|quit|exit|skip)\b|(?:否|拒绝|取消|退出|不允许|不同意|不)(?=[\s，,。.:：(（]|$))|without trusting/iu;
const ALWAYS_RE = /don.?t ask again|during this session|for (?:this|the) session|for the rest of|always allow|本次会话|本会话|不再询问/iu;
const NOT_ALWAYS_RE = /auto mode|switch to|bypass|自动模式/iu;
const QUESTION_RE = /[?？]\s*$/u;
const INLINE_QUESTION_RE = /[?？](?:\s|$)/u;
const CURSOR_PREFIX_RE = /^\s*[❯›>▶►→]\s*/u;
const UNNUMBERED_OPTION_RE = /^\s*(?:([❯›>▶►→])\s+)?(.+?)\s*$/u;
const STARTUP_WARNING_RE = /\b(?:bypass permissions|trust this folder|accessing workspace|quick safety check|warning:)\b|信任此文件夹|跳过权限/iu;
const STARTUP_OPTION_RE = /\b(?:trust this folder|i accept|no,\s*exit|no,\s*quit|yes,\s*continue)\b|信任|退出/iu;
const CLAUDE_THEME_HEADING_RE = /^choose the text style\b.*$/iu;
const CLAUDE_THEME_FOOTER_RE = /(?:press\s+)?enter\s+to\s+continue\b/iu;
const CLAUDE_THEME_OPTION_RE = /(?:auto\s*\(match terminal\)|\b(?:dark|light)\s+mode\b|colorblind|ansi colors)/iu;
const CLAUDE_THEME_UNNUMBERED_OPTION_RE = /^\s*(?:[❯›>▶►→]\s*)?(?:[✓✔]\s*)?(.+?)\s*$/u;
const TRUST_DIALOG_RE = /\b(?:trust|信任)\b.*(?:directory|folder|workspace|contents|files|目录|文件夹)|(?:directory|folder|workspace|目录|文件夹).*\b(?:trust|信任)\b/iu;
const TRUST_OPTION_RE = /trust this folder|without trusting|信任/iu;
const SETTING_CONFIRM_QUESTION_RE = /^(?:change effort level|switch model)\?$/iu;
const SETTING_CONFIRM_DETAIL_RE = /your next response will be slower and use more tokens|this conversation is cached for the current|full history gets re-read/iu;
const TOOL_OR_COMMAND_LINE_RE = /^(?:[A-Za-z][\w.-]{0,60}\(.*\)|\$\s)/u;
const CONFIRM_FOOTER_RE = /press enter to (?:continue|confirm)|enter to confirm|enter continue/iu;
const CONFIRM_SKIP_RE = /^enter\s+confirm\s*·\s*esc\s+skip$/iu;
const HOOKS_REVIEW_RE = /^hooks need review$/iu;
const CURSOR_OPTION_RE = /^\s*[❯›>▶►→]\s*(?:\d{1,2}[.)]\s+)?/u;
const NOISE_RE = /^(tip:|esc to cancel|enter to confirm|tab to amend|press enter|↑\/↓|ctrl\+)/iu;
/** How far above the bottom of the screen the last option may sit (a footer and blank lines follow it). */
const TAIL_LINES = 8;
const BODY_LINES = 12;

function clean(line: string): string {
  return line.replace(BOX_EDGE_RE, "").trimEnd();
}

function keyOf(number: string, label: string): string {
  const hotkey = /\((esc|[a-z])\)\s*$/iu.exec(label);
  return hotkey ? hotkey[1]!.toLowerCase() : number;
}

function cursorKeys(cursorIndex: number, targetIndex: number): string[] {
  const delta = targetIndex - cursorIndex;
  if (delta > 0) return [...Array<string>(delta).fill("down"), "enter"];
  if (delta < 0) return [...Array<string>(-delta).fill("up"), "enter"];
  return ["enter"];
}

/** Claude's first-run theme picker is a numbered cursor menu without a
 * question mark or a yes/no pair. It must be handled before the generic
 * approval parser, which deliberately rejects ordinary numbered text. */
function parseClaudeThemeScreen(lines: string[]): ScreenPrompt | null {
  const headingIndex = lines.findIndex((line) => CLAUDE_THEME_HEADING_RE.test(line));
  if (headingIndex < 0) return null;
  const footerIndex = lines.findIndex((line, index) => index > headingIndex && CLAUDE_THEME_FOOTER_RE.test(line));
  if (footerIndex < 0) return null;

  const found: Array<{ number: string; label: string; selected: boolean }> = [];
  let numbered = false;
  for (let index = headingIndex + 1; index < footerIndex; index += 1) {
    const match = OPTION_RE.exec(lines[index]!);
    if (match && CLAUDE_THEME_OPTION_RE.test(match[2]!)) {
      numbered = true;
      found.push({ number: match[1]!, label: match[2]!.trim(), selected: CURSOR_PREFIX_RE.test(lines[index]!) });
      continue;
    }
    const unnumbered = CLAUDE_THEME_UNNUMBERED_OPTION_RE.exec(lines[index]!);
    if (unnumbered && CLAUDE_THEME_OPTION_RE.test(unnumbered[1]!)) {
      found.push({ number: String(found.length + 1), label: unnumbered[1]!.trim(), selected: CURSOR_PREFIX_RE.test(lines[index]!) });
    }
  }
  if (found.length < 2 || found[0]!.number !== "1") return null;
  if (numbered) {
    for (let index = 0; index < found.length; index += 1) {
      if (Number(found[index]!.number) !== index + 1) return null;
    }
  }

  const selected = found.findIndex((entry) => entry.selected);
  const cursorIndex = selected >= 0 ? selected : 0;
  const options = found.map((entry, index) => ({
    number: entry.number,
    label: entry.label,
    key: entry.number,
    keys: cursorKeys(cursorIndex, index),
  }));
  const question = lines[headingIndex]!.trim();
  const fingerprint = createHash("sha256")
    .update(JSON.stringify(["choice", question, options.map((option) => option.label)]))
    .digest("hex")
    .slice(0, 32);
  return { mode: "choice", title: question, body: [], question, options, fingerprint };
}

/** The approval dialog at the bottom of a screen, or null when there is none. */
export function parsePromptScreen(text: string): ScreenPrompt | null {
  if (typeof text !== "string" || !text) return null;
  const lines = text.split(/\r?\n/).map(clean);
  while (lines.length && !lines[lines.length - 1]!.trim()) lines.pop();
  if (!lines.length) return null;
  const theme = parseClaudeThemeScreen(lines);
  if (theme) return theme;
  // the last numbered option near the bottom
  let last = -1;
  for (let i = lines.length - 1; i >= Math.max(0, lines.length - TAIL_LINES); i -= 1) {
    if (OPTION_RE.test(lines[i]!)) {
      last = i;
      break;
    }
  }
  const found: Array<{ number: string; label: string; selected: boolean }> = [];
  let first = last;
  let numbered = true;
  if (last >= 0) {
    // walk up over consecutive numbered options: n, n-1, ... 1, joining wrapped continuation lines
    let pendingCont: string[] = [];
    for (let i = last; i >= 0; i -= 1) {
      const line = lines[i]!;
      const match = OPTION_RE.exec(line);
      if (!match) {
        const trimmed = line.trim();
        if (!trimmed || pendingCont.length >= 4 || RULE_RE.test(trimmed) || QUESTION_RE.test(trimmed) || NOISE_RE.test(trimmed)) break;
        pendingCont.unshift(trimmed);
        continue;
      }
      const expected = found.length ? Number(found[0]!.number) - 1 : undefined;
      if (expected !== undefined && Number(match[1]) !== expected) break;
      const label = pendingCont.length ? [match[2]!.trim(), ...pendingCont].join(" ") : match[2]!.trim();
      pendingCont = [];
      found.unshift({ number: match[1]!, label, selected: CURSOR_PREFIX_RE.test(line) });
      first = i;
      if (match[1] === "1") break;
    }
    if (found.length < 2 || found[0]!.number !== "1") found.length = 0;
  }
  if (found.length === 0) {
    // Fallback for unnumbered cursor-selected startup dialogs (e.g. Claude's `> No, exit` / `  Yes, I accept`).
    numbered = false;
    let cursorLine = -1;
    for (let i = lines.length - 1; i >= Math.max(0, lines.length - TAIL_LINES); i -= 1) {
      const line = lines[i]!;
      if (!CURSOR_PREFIX_RE.test(line)) continue;
      const label = line.replace(CURSOR_PREFIX_RE, "").trim();
      if (label && (YES_RE.test(label) || NO_RE.test(label))) {
        cursorLine = i;
        break;
      }
    }
    if (cursorLine < 0) return null;
    const isUnnumberedOption = (line: string): { label: string; selected: boolean } | null => {
      if (!line.trim() || RULE_RE.test(line) || NOISE_RE.test(line.trim())) return null;
      const match = UNNUMBERED_OPTION_RE.exec(line);
      if (!match) return null;
      const label = match[2]!.trim();
      if (!label || label.length > 100 || !(YES_RE.test(label) || NO_RE.test(label))) return null;
      return { label, selected: Boolean(match[1]) };
    };
    first = cursorLine;
    last = cursorLine;
    while (first > 0 && isUnnumberedOption(lines[first - 1]!)) first -= 1;
    while (last + 1 < lines.length && isUnnumberedOption(lines[last + 1]!)) last += 1;
    if (last - first + 1 < 2 || last - first + 1 > 4) return null;
    for (let i = first; i <= last; i += 1) {
      const parsed = isUnnumberedOption(lines[i]!);
      if (!parsed) return null;
      found.push({ number: String(i - first + 1), label: parsed.label, selected: parsed.selected });
    }
    if (!found.some((entry) => STARTUP_OPTION_RE.test(entry.label)) &&
        !lines.slice(Math.max(0, first - BODY_LINES), first).some(line => SETTING_CONFIRM_QUESTION_RE.test(line.trim()))) return null;
  }
  const below = lines.slice(last + 1).map((line) => line.trim()).filter(Boolean);
  // Numbered Yes/No text in the previous response must never capture the live composer.
  if (below.some(line => /^[›❯](?:\s|$)/u.test(line))) return null;
  const cursorIndex = found.findIndex((entry) => entry.selected);
  const footer = below.at(-1) ?? "";
  const confirmSkip = CONFIRM_SKIP_RE.test(footer);
  const reviewHooks = /^review hooks$/iu.test(found[0]!.label);
  if (reviewHooks) {
    // A partially painted menu must never offer just Review and Trust all. Narrow
    // terminals may wrap the last option over several lines before the footer.
    if (!numbered || found.length !== 3 || found.filter((entry) => entry.selected).length !== 1) return null;
    if (!confirmSkip && !CONFIRM_FOOTER_RE.test(footer)) return null;
    const lastLabel = [found[2]!.label, ...below.slice(0, -1)].join(" ");
    if (!/^continue without trusting(?: \([^()]+\))?$/iu.test(lastLabel)) return null;
    found[2]!.label = lastLabel;
  }
  const hasHotkey = (label: string) => /\((esc|[a-z])\)\s*$/iu.test(label);
  if (!reviewHooks && numbered && below.length > 0 && found.length > 0) {
    const extra: string[] = [];
    for (const entry of below) {
      if (extra.length >= 2 || RULE_RE.test(entry) || NOISE_RE.test(entry) || CONFIRM_FOOTER_RE.test(entry) || CONFIRM_SKIP_RE.test(entry)) break;
      extra.push(entry);
    }
    if (extra.length && hasHotkey(extra.at(-1)!)) {
      found[found.length - 1]!.label = [found[found.length - 1]!.label, ...extra].join(" ");
    }
  }
  const confirmFooter = (confirmSkip && (reviewHooks || below.length === 1)) || below.some((line) => CONFIRM_FOOTER_RE.test(line));
  const hasStartupOption = found.some((entry) => STARTUP_OPTION_RE.test(entry.label));
  const useCursorNav = cursorIndex >= 0 && (!numbered || hasStartupOption || confirmFooter);
  const options: ScreenOption[] = found.map((entry, index) => {
    const key = numbered ? keyOf(entry.number, entry.label) : "enter";
    const keys = useCursorNav && !(numbered && hasHotkey(entry.label)) ? cursorKeys(cursorIndex, index) : [key];
    return { number: numbered ? entry.number : "", label: entry.label, key, keys };
  });
  // Standard prompts put Yes first; workspace trust dialogs (e.g. Claude new worktree) put "1. No, exit" before "2. Yes, I trust this folder".
  const isYes = (label: string) => YES_RE.test(label) && !NO_RE.test(label);
  const allow = isYes(options[0]!.label)
    ? options[0]!
    : NO_RE.test(options[0]!.label)
      ? options.find((option) => isYes(option.label))
      : undefined;
  const deny = reviewHooks ? options.at(-1) : options.find((option) => option !== allow && NO_RE.test(option.label));
  const hasYesNo = Boolean(allow && deny);
  // A non-Yes/No menu only qualifies when it has both a TUI selection cursor and an Enter-to-confirm footer.
  if (!hasYesNo && !(cursorIndex >= 0 && confirmFooter)) return null;
  const always = hasYesNo
    ? options.find((option) => option !== allow && option !== deny && isYes(option.label) && ALWAYS_RE.test(option.label) && !NOT_ALWAYS_RE.test(option.label))
    : undefined;
  // the dialog above the options, up to its top rule
  const above: string[] = [];
  for (let i = first - 1; i >= 0 && above.length < BODY_LINES; i -= 1) {
    const line = lines[i]!;
    if (!line.trim()) continue;
    if (RULE_RE.test(line)) {
      // a solid rule closes the dialog; the dotted ones (╌) only separate its parts
      if (/[─━═]{8,}/u.test(line) && !/[╌┄┈╍┅┉]/u.test(line)) break;
      continue;
    }
    above.unshift(line.trim());
  }
  const meaningful = above.filter((line) => !NOISE_RE.test(line));
  // Claude asks right above the options; Codex asks first and shows the command below the question.
  // Workspace trust / bypass-permissions startup dialogs may wrap a question mid-line or show a
  // WARNING banner without a trailing `?`, paired with explicit trust/accept/exit options and a cursor or footer.
  // Codex's hooks warning has no question mark. Keep the count and sandbox
  // warning in screen order, excluding any previous conversation above it.
  let q = meaningful.length - 1;
  const heading = reviewHooks ? HOOKS_REVIEW_RE : QUESTION_RE;
  while (q >= 0 && !heading.test(meaningful[q]!)) q -= 1;
  if (reviewHooks && (q < 0 || !/outside the sandbox/iu.test(meaningful.slice(q + 1).join(" ")))) return null;
  if (q < 0) {
    let inline = meaningful.length - 1;
    while (inline >= 0 && !INLINE_QUESTION_RE.test(meaningful[inline]!)) inline -= 1;
    if (inline >= 0) {
      q = inline;
    } else {
      const hasCursor = lines.slice(first, last + 1).some((line) => CURSOR_OPTION_RE.test(line));
      const hasFooter = lines.slice(last + 1).some((line) => NOISE_RE.test(line.trim()));
      const hasStartupOption = options.some((option) => STARTUP_OPTION_RE.test(option.label));
      if (meaningful.length > 0 && hasStartupOption && (hasCursor || hasFooter) && meaningful.some((line) => STARTUP_WARNING_RE.test(line))) {
        q = 0;
      } else if (meaningful.length > 0 && cursorIndex >= 0 && confirmFooter) {
        q = meaningful.length - 1;
      }
    }
  }
  if (q < 0) return null;
  const question = meaningful[q]!;
  const after = meaningful.slice(q + 1);
  const before = meaningful.slice(0, q);
  const title = after.length ? question : (before[0] ?? "");
  const body = after.length ? after : before.slice(1);
  const allText = [title, ...body, question].join("\n");
  const trust = !reviewHooks && (TRUST_DIALOG_RE.test(allText) || options.some((option) => TRUST_OPTION_RE.test(option.label)));
  const settingConfirm = !reviewHooks && !trust && !always && hasYesNo && options.length === 2 && cursorIndex >= 0
    && found.filter(entry => entry.selected).length === 1
    && /^yes(?:$|, (?:switch|change|continue)\b)/iu.test(allow!.label) && /^no\b/iu.test(deny!.label)
    && SETTING_CONFIRM_QUESTION_RE.test(question.trim())
    && !meaningful.some((line) => TOOL_OR_COMMAND_LINE_RE.test(line) || STARTUP_WARNING_RE.test(line) || TRUST_DIALOG_RE.test(line))
    && SETTING_CONFIRM_DETAIL_RE.test(meaningful.join(" ").replace(/\s+/g, " "));
  const mode: ScreenPrompt["mode"] = !hasYesNo || trust || settingConfirm ? "choice" : "permission";
  const fingerprint = createHash("sha256")
    .update(JSON.stringify([mode, title, body, question, options.map((option) => option.label)]))
    .digest("hex")
    .slice(0, 32);
  return {
    mode,
    ...(trust ? { trust: true } : {}),
    ...(settingConfirm ? { settingConfirm: true } : {}),
    title,
    body,
    question,
    options,
    ...(allow ? { allow } : {}),
    ...(always ? { always } : {}),
    ...(deny ? { deny } : {}),
    fingerprint,
  };
}

/** The card's tool name and text for a dialog. `Read(path)` names the tool and its argument. */
export function promptCard(prompt: ScreenPrompt, engine: CliEngine): { tool: string; summary: string; detail?: string } {
  const call = prompt.body.map((line) => /^([A-Za-z][\w.-]{0,60})\((.*)\)$/u.exec(line)).find((match) => match !== null);
  const command = [prompt.title, ...prompt.body].find((line) => /^\$\s/u.test(line));
  const tool = call ? call[1]! : command && engine === "codex" ? "shell" : prompt.title || (engine === "codex" ? "Codex" : "Claude");
  const lines = call ? prompt.body.filter((line) => line !== call[0]) : prompt.body;
  const summary = call ? call[2]! : (command?.replace(/^\$\s+/u, "") ?? lines[0] ?? prompt.question);
  const rest = [prompt.title, ...lines].filter((line) => line && line !== tool && line !== summary && line !== `$ ${summary}`);
  return {
    tool: clipUnits(tool, CLI_LIMITS.requestTool),
    summary: clipUnits(summary, SUMMARY_MAX),
    ...(rest.length ? { detail: clipUnits(rest.join("\n"), CLI_LIMITS.requestDetail) } : {}),
  };
}

/** The interactive question card for a terminal choice / trust dialog. */
export function promptQuestionCard(prompt: ScreenPrompt, engine: CliEngine): { tool: string; summary: string; questions: CliRequestQuestion[] } {
  const contextLines: string[] = [];
  if (prompt.title && prompt.title !== prompt.question) contextLines.push(prompt.title);
  for (const line of prompt.body) {
    if (line && line !== prompt.question && line !== prompt.title) contextLines.push(line);
  }
  const cleanContext = contextLines.map((line) => line.replace(/^[>›❯]\s+/u, "").trim()).filter(Boolean);
  const questionText = [prompt.question, ...cleanContext].join("\n");
  const header = prompt.trust ? "目录信任" : (engine === "codex" ? "Codex" : "Claude");
  const clippedQuestion = clipUnits(questionText, CLI_LIMITS.requestQuestion);
  const options = prompt.options
    .slice(0, CLI_LIMITS.requestOptions)
    .map((option) => ({ label: clipUnits(option.label, CLI_LIMITS.requestOption) }));
  return {
    tool: TERMINAL_PROMPT_TOOL,
    summary: clipUnits(prompt.question, SUMMARY_MAX),
    questions: [{ header: clipUnits(header, CLI_LIMITS.requestOption), question: clippedQuestion, options, multiSelect: false, allowOther: false }],
  };
}

// ---------------------------------------------------------------------------
// Tracking the dialogs of nex_bot's terminals

export interface ScreenTerminal {
  ref: CliSessionRef;
  engine: CliEngine;
  address: string;
  /** The terminal may restart at the same address with the same startup menu. */
  instance?: string;
  /** Ownership binding captured at prompt discovery time so `press` never hits a reused terminal (P1.06). */
  launchId?: string;
  teamBindingId?: string;
  scopeKey?: string;
  hcGeneration?: number;
}

function sameTerminal(a: ScreenTerminal, b: ScreenTerminal): boolean {
  return (
    a.ref === b.ref &&
    a.address === b.address &&
    a.instance === b.instance &&
    a.launchId === b.launchId &&
    a.teamBindingId === b.teamBindingId &&
    a.scopeKey === b.scopeKey &&
    a.hcGeneration === b.hcGeneration
  );
}

export interface ScreenPromptsOptions {
  /** nex_bot's live Claude and Codex terminals */
  terminals: () => ScreenTerminal[];
  /** whether a hook or a daemon already reports a prompt of this session */
  reported: (ref: CliSessionRef, prompt?: ScreenPrompt) => boolean;
  /** whether the session may be waiting on a dialog (herdr says blocked, or the CLI's status says waiting) */
  maybeWaiting: (terminal: ScreenTerminal) => Promise<boolean>;
  read: (terminal: ScreenTerminal) => Promise<string>;
  press: (address: string, keys: string[], terminal?: ScreenTerminal) => Promise<void>;
  emit: (message: DeviceCliMessage) => boolean;
  linked: () => boolean;
  now?: () => number;
  /** A dialog must stay this long before it becomes a card, so a hook that reports it wins. Default 4 s (Claude), 1 s (Codex). */
  graceMs?: (engine: CliEngine, ref: CliSessionRef) => number;
  ttlMs?: number;
  log?: (message: string) => void;
}

interface Open {
  id: string;
  terminal: ScreenTerminal;
  prompt: ScreenPrompt;
  answering?: boolean;
  message: Extract<DeviceCliMessage, { type: "cli.request" }>;
  announced: boolean;
}

export class ScreenPromptError extends Error {
  constructor(readonly code: "not_found" | "invalid", message?: string) {
    super(message ?? code);
  }
}

const SCREEN_TTL_MS = 30 * 60_000;
const ANSWERED_COOLDOWN_MS = 2500;

export class ScreenPrompts {
  private readonly open = new Map<CliSessionRef, Open>();
  /** closes Core did not hear because the link was down; deduped by id and flushed on relink() */
  private readonly unsent = new Map<string, "terminal" | "gone" | "timeout">();
  /** when each dialog was first seen, by session */
  private readonly seen = new Map<CliSessionRef, { terminal: ScreenTerminal; fingerprint: string; at: number }>();
  /** cooldown after answering via hook/daemon so a stale terminal frame does not raise a duplicate card */
  private readonly cooldown = new Map<CliSessionRef, { until: number; fingerprint?: string }>();
  private scanning = false;
  /** Monotonic generation incremented on clear() so stale scans or failed presses cannot repopulate state across scopes (R4.04). */
  private clearGeneration = 0;

  constructor(private readonly options: ScreenPromptsOptions) {}

  private now(): number {
    return (this.options.now ?? Date.now)();
  }

  /** Suppresses terminal scraping briefly after a hook/daemon/question card was answered on `ref`. */
  noteAnswered(ref: CliSessionRef, ms = ANSWERED_COOLDOWN_MS): void {
    this.cooldown.set(ref, { until: this.now() + ms });
    this.seen.delete(ref);
    const open = this.open.get(ref);
    if (open) this.close(open, "terminal");
  }

  hasPendingFor(ref: CliSessionRef): boolean {
    return this.open.has(ref);
  }

  owns(id: string): boolean {
    for (const open of this.open.values()) if (open.id === id) return true;
    return false;
  }

  get openCount(): number {
    return this.open.size;
  }

  /** One look at every terminal. Overlapping calls are dropped. */
  async scan(): Promise<void> {
    if (this.scanning) return;
    this.scanning = true;
    const scanGen = this.clearGeneration;
    try {
      const terminals = this.options.terminals();
      if (this.clearGeneration !== scanGen) return;
      const live = new Set(terminals.map((terminal) => terminal.ref));
      for (const [ref, open] of Array.from(this.open)) if (!live.has(ref)) this.close(open, "gone");
      for (const ref of Array.from(this.seen.keys())) if (!live.has(ref)) this.seen.delete(ref);
      for (const ref of this.cooldown.keys()) if (!live.has(ref)) this.cooldown.delete(ref);
      for (const terminal of terminals) {
        if (this.clearGeneration !== scanGen) return;
        try {
          await this.look(terminal, scanGen);
        } catch (error) {
          this.options.log?.(`screen prompt of ${terminal.ref}: ${String(error)}`);
        }
      }
    } finally {
      this.scanning = false;
    }
  }

  private async look(terminal: ScreenTerminal, scanGen: number): Promise<void> {
    if (this.clearGeneration !== scanGen) return;
    const open = this.open.get(terminal.ref);
    if (open?.answering) return;
    if (this.options.reported(terminal.ref)) {
      // the hook or daemon has the prompt: its card is the one to answer
      if (open) this.close(open, "terminal");
      this.seen.delete(terminal.ref);
      return;
    }
    const waiting = await this.options.maybeWaiting(terminal);
    if (this.clearGeneration !== scanGen) return;
    const prompt = waiting || open ? parsePromptScreen(await this.options.read(terminal)) : null;
    if (this.clearGeneration !== scanGen) return;
    if (open !== this.open.get(terminal.ref) || open?.answering) return;
    const cooldown = this.cooldown.get(terminal.ref);
    if (cooldown && (this.now() >= cooldown.until || (cooldown.fingerprint && cooldown.fingerprint !== prompt?.fingerprint))) {
      this.cooldown.delete(terminal.ref);
    }
    if (this.cooldown.has(terminal.ref) || (prompt && this.options.reported(terminal.ref, prompt))) {
      if (open) this.close(open, "terminal");
      this.seen.delete(terminal.ref);
      return;
    }
    if (open && !sameTerminal(terminal, open.terminal)) this.close(open, "gone");
    else if (open && (!prompt || prompt.fingerprint !== open.prompt.fingerprint)) this.close(open, "terminal");
    if (!prompt) {
      this.seen.delete(terminal.ref);
      return;
    }
    if (this.open.get(terminal.ref)?.prompt.fingerprint === prompt.fingerprint) return;
    const now = this.now();
    const grace = this.options.graceMs?.(terminal.engine, terminal.ref) ?? (terminal.engine === "claude" ? 4000 : 1000);
    const seen = this.seen.get(terminal.ref);
    if (!seen || !sameTerminal(terminal, seen.terminal) || seen.fingerprint !== prompt.fingerprint) {
      this.seen.set(terminal.ref, { terminal, fingerprint: prompt.fingerprint, at: now });
      if (grace > 0) return;
    } else if (now - seen.at < grace) {
      return;
    }
    const message: Extract<DeviceCliMessage, { type: "cli.request" }> = prompt.mode === "choice"
      ? {
          type: "cli.request",
          ref: terminal.ref,
          id: randomUUID(),
          kind: "question",
          ...promptQuestionCard(prompt, terminal.engine),
          expiresAt: now + (this.options.ttlMs ?? SCREEN_TTL_MS),
        }
      : {
          type: "cli.request",
          ref: terminal.ref,
          id: randomUUID(),
          kind: "permission",
          ...promptCard(prompt, terminal.engine),
          ...(prompt.always ? { always: true } : {}),
          expiresAt: now + (this.options.ttlMs ?? SCREEN_TTL_MS),
        };
    if (this.clearGeneration !== scanGen) return;
    // Preserve discovery-time ownership even if the request is first sent on relink.
    if (terminal.teamBindingId) message.teamBindingId = terminal.teamBindingId;
    const entry: Open = { id: message.id, terminal, prompt, message, announced: false };
    this.open.set(terminal.ref, entry);
    if (this.options.linked() && this.options.emit(message)) entry.announced = true;
  }

  private recordUnsent(id: string, by: "terminal" | "gone" | "timeout"): void {
    if (this.unsent.has(id) || this.unsent.size < 200) this.unsent.set(id, by);
  }

  private close(open: Open, by: "terminal" | "gone" | "timeout"): void {
    if (this.open.get(open.terminal.ref) !== open) return;
    this.open.delete(open.terminal.ref);
    if (open.announced || by === "gone") {
      const sent = (this.options.linked() || by === "gone") && this.options.emit({ type: "cli.request.resolved", id: open.id, by });
      if (!sent) this.recordUnsent(open.id, by);
    }
  }

  /** Core came back: flush buffered closures, expire stale cards, and announce the live open cards again. */
  relink(): void {
    if (!this.options.linked()) return;
    for (const [id, by] of Array.from(this.unsent.entries())) {
      if (this.options.emit({ type: "cli.request.resolved", id, by })) {
        this.unsent.delete(id);
      }
    }
    const now = this.now();
    for (const open of Array.from(this.open.values())) {
      if (open.message.expiresAt <= now) this.close(open, "timeout");
      else if (this.options.emit(open.message)) open.announced = true;
    }
  }

  /** Presses the dialog's key(s), but only while the same dialog is on the screen. */
  async answer(args: { id: string; decision: "allow" | "deny"; always?: boolean; answers?: Record<string, string> }, deadline = Infinity): Promise<string> {
    const answerGen = this.clearGeneration;
    const open = [...this.open.values()].find((entry) => entry.id === args.id);
    if (!open || open.answering) throw new ScreenPromptError("not_found", "request is closed");
    const { terminal } = open;
    const current = parsePromptScreen(await this.options.read(terminal));
    if (this.clearGeneration !== answerGen || this.open.get(terminal.ref) !== open || open.answering) {
      throw new ScreenPromptError("not_found", "request is closed");
    }
    if (!current || current.fingerprint !== open.prompt.fingerprint || this.options.reported(terminal.ref, current) ||
        !this.options.linked() || this.now() >= Math.min(open.message.expiresAt, deadline) ||
        !this.options.terminals().some((live) => sameTerminal(live, terminal))) {
      this.close(open, "terminal");
      throw new ScreenPromptError("not_found", "request is closed");
    }
    let keys: string[];
    if (current.mode === "choice") {
      if (args.decision === "deny") {
        keys = current.deny ? current.deny.keys : ["esc"];
      } else {
        const questionKey = open.message.questions?.[0]?.question;
        const picked = questionKey ? args.answers?.[questionKey] : undefined;
        const chosen = picked
          ? current.options.find((option) => option.label === picked || clipUnits(option.label, CLI_LIMITS.requestOption) === picked)
          : undefined;
        if (!chosen) throw new ScreenPromptError("invalid", "请选择有效选项");
        keys = chosen.keys;
      }
    } else {
      const option = args.decision === "deny" ? current.deny : args.always === true && current.always ? current.always : current.allow;
      if (!option) throw new ScreenPromptError("invalid", "选项不可用");
      keys = option.keys;
    }
    // The key RPC can take longer than a scan. Keep the card claimed until it settles.
    open.answering = true;
    try {
      await this.options.press(terminal.address, keys, terminal);
      if (this.clearGeneration === answerGen && this.open.get(terminal.ref) === open) {
        this.open.delete(terminal.ref);
        this.seen.delete(terminal.ref);
        if (terminal.engine === "codex") {
          this.cooldown.set(terminal.ref, { until: this.now() + ANSWERED_COOLDOWN_MS, fingerprint: current.fingerprint });
        }
      }
    } catch (error) {
      // Only keep the card if clear() did not reset scope/generation AND the exact original launch is still live (R4.04).
      if (this.open.get(terminal.ref) === open) {
        const stillLive = this.clearGeneration === answerGen && this.options.terminals().some((t) => sameTerminal(t, terminal));
        if (!stillLive) this.open.delete(terminal.ref);
      }
      throw error;
    } finally {
      open.answering = false;
    }
    return "ok";
  }

  /** Resolves all open screen-prompt approval cards as `gone` and returns closed request IDs (S2.35). */
  resolveAllAsGoneIds(): string[] {
    this.clearGeneration += 1;
    const ids: string[] = [];
    for (const open of Array.from(this.open.values())) {
      this.close(open, "gone");
      ids.push(open.id);
    }
    this.open.clear();
    this.seen.clear();
    this.cooldown.clear();
    return ids;
  }

  /** Resolves all open screen-prompt approval cards as `gone` and clears state (R06/F01). */
  resolveAllAsGone(): number {
    return this.resolveAllAsGoneIds().length;
  }

  /** Forgets everything without telling Core (the bridge is going away or switching scope). */
  clear(): void {
    this.clearGeneration += 1;
    this.open.clear();
    this.seen.clear();
    this.unsent.clear();
    this.cooldown.clear();
  }
}
