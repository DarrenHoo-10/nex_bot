import { isCliCommandRecord, isInterruptRecord, parseCliAgentMessage, stripLeadingMemoryContext, unwrapPastedContent } from "../../../shared/cli-agents.ts";
import { isTeamPromptText, requestText, ROUTINE_REQUESTS, TEAM_LINE } from "../../../shared/cli-turn-text.ts";

// First-line sender headers for automated messages written into CLI sessions.
// Human user messages are never modified; automated sources that already carry
// an equivalent provenance header are left untouched.

export const TEAM_REPORT_HEADER = "[NexAgent 协作回报 · 非用户指令]";
export const TEAM_SENDER_HEADER = "[来自协作 Team，不是用户本人]";
export const SUPERVISOR_SENDER_HEADER = "[来自自动监督，不是用户本人]";

const BOT_HEADER_RE = /^\s*\[来自 Bot「[^」\r\n]+」，不是用户本人\](?:\r?\n|$)/;
const TEAM_HEADER_RE = /^\s*(?:\[来自协作 Team，不是用户本人\](?:\r?\n|$)|\[NexAgent team\]\s+From\s+|\[NexAgent\]\s+(?:The lead assigned you a task\.|You have \d+ new team messages?\.|Your turn ended without a report\.))/;
const SUPERVISOR_HEADER_RE = /^\s*\[来自自动监督，不是用户本人\](?:\r?\n|$)/;

export type PromptSpeaker = "user" | "bot" | "team" | "system";

export function promptSpeaker(raw: string, digest = false): PromptSpeaker {
  const text = stripLeadingMemoryContext(unwrapPastedContent(raw)).trim();
  if (BOT_HEADER_RE.test(text)) return "bot";
  if (TEAM_HEADER_RE.test(text) || text.startsWith(TEAM_REPORT_HEADER) || isTeamPromptText(text) || (digest && TEAM_LINE.test(text))) return "team";
  if (SUPERVISOR_HEADER_RE.test(text) || isCliCommandRecord(text) || isInterruptRecord(text) || parseCliAgentMessage(text)) return "system";
  const request = requestText(text);
  return !request || ROUTINE_REQUESTS.has(request) ? "system" : "user";
}

/** Matches a leading Bot provenance header line (including trailing newlines) for prompt hash normalization. */
export const LEADING_BOT_SENDER_HEADER = /^\s*\[来自 Bot「[^」\r\n]+」，不是用户本人\](?:\r?\n)*/;

export function botSenderHeader(botName: string): string {
  const clean = botName.replace(/[\r\n]+/g, " ").replace(/」/g, "").trim() || "Bot";
  return `[来自 Bot「${clean}」，不是用户本人]`;
}

/** Prepends the Bot provenance header as the first line unless an equivalent header is already present. */
export function prependBotSenderHeader(botName: string, text: string): string {
  if (BOT_HEADER_RE.test(text)) return text;
  return `${botSenderHeader(botName)}\n${text}`;
}

/** Prepends the collaboration Team provenance header unless an equivalent Team header is already present. */
export function prependTeamSenderHeader(text: string): string {
  if (TEAM_HEADER_RE.test(text)) return text;
  return `${TEAM_SENDER_HEADER}\n${text}`;
}

/** Prepends the automatic supervisor provenance header unless already present. */
export function prependSupervisorSenderHeader(text: string): string {
  if (SUPERVISOR_HEADER_RE.test(text)) return text;
  return `${SUPERVISOR_SENDER_HEADER}\n${text}`;
}
