import type { GroupDelivery, GroupDiscuss, GroupMessage, GroupRules } from "../../shared/personal-groups";
import { str, type RecordRow } from "./api";

export const HANDOFF_MESSAGE = "就按这个做，做完告诉我";
export const RESPOND_MESSAGE = "再碰一轮";
export const SUMMARY_PICK_LIMIT = 5;

const WORKING_DELIVERY = new Set(["queued", "running"]);
const DISCUSS_STAGES = new Set(["opinion", "respond", "summary"]);

/** Explicit composer target: `"auto"` follows quote/lead, `"all"` opens a round, otherwise a specific member ID. */
export type WhoTarget = "auto" | "all" | string;

export interface AnswerPlan {
  mode: "all" | "members" | "none";
  discuss?: GroupDiscuss;
  mentions: string[];
  displayIds: string[];
}

export interface ThinkingSummary {
  /** Whether deliveries can stay collapsed into the single 「在想」/「在收尾」 line. */
  collapsible: boolean;
  /** True when only the lead is summarizing. */
  summarizing: boolean;
  /** Deduplicated bot IDs actively thinking (or summarizing). */
  botIds: string[];
}

export interface SummaryActionsPlan {
  summaryId: string;
  canRespond: boolean;
  handoffIds: string[];
}

/** First sentence of a Bot's description/instructions, matching Core's fallback angle rule. */
export function firstSentence(text: string): string {
  return text.trim().split(/[。！？!?\n]|\.\s/u)[0]?.trim() ?? "";
}

export function defaultMemberAngle(bot: RecordRow | undefined): string {
  if (!bot) return "";
  return firstSentence(str(bot.description) || str(bot.instructions));
}

export function memberAngle(botId: string | null, angles: GroupRules["angles"], bot?: RecordRow): string {
  const custom = botId ? angles?.[botId]?.trim() : "";
  return custom || defaultMemberAngle(bot);
}

/** Only keys whose trimmed angle changed for current members; empty string deletes a saved angle. */
export function diffAngles(
  initial: Readonly<Record<string, string>> | undefined,
  draft: Readonly<Record<string, string>>,
  memberIds: readonly string[],
): Record<string, string> | undefined {
  const patch: Record<string, string> = {};
  for (const id of memberIds) {
    const before = (initial?.[id] ?? "").trim();
    const after = (draft[id] ?? "").trim();
    if (after !== before) patch[id] = after;
  }
  return Object.keys(patch).length ? patch : undefined;
}

/** Who will actually answer the next message, matching Core's routing and `canDiscuss`. */
export function resolveAnswerers(input: {
  target: WhoTarget;
  written: readonly string[];
  quoteSenderId?: string | null;
  memberIds: readonly string[];
  leadId: string | null;
  canDiscuss?: boolean;
}): AnswerPlan {
  const memberSet = new Set(input.memberIds);
  const validLead = input.leadId && memberSet.has(input.leadId) ? input.leadId : null;
  const allowDiscuss = input.canDiscuss === true && input.memberIds.length >= 2 && !!validLead;
  const written = input.written.filter((id) => memberSet.has(id));
  const quoteMember = input.quoteSenderId && memberSet.has(input.quoteSenderId) ? input.quoteSenderId : null;
  const target: WhoTarget = input.target === "all" && !allowDiscuss ? "auto" : input.target;

  if (target === "all") {
    // The lead closes a round and never opens one. Naming only the lead is a plain question.
    const speakers = written.filter((id) => id !== validLead);
    if (speakers.length) return { mode: "members", discuss: "opinion", mentions: speakers, displayIds: speakers };
    if (!written.length) return { mode: "all", discuss: "opinion", mentions: [], displayIds: [...input.memberIds] };
  }
  if (written.length) {
    return { mode: "members", mentions: written, displayIds: written };
  }
  if (target !== "auto" && memberSet.has(target)) {
    const needsMention = target !== validLead || (!!quoteMember && quoteMember !== target);
    return { mode: "members", mentions: needsMention ? [target] : [], displayIds: [target] };
  }
  if (quoteMember) {
    return { mode: "members", mentions: [], displayIds: [quoteMember] };
  }
  if (validLead) {
    return { mode: "members", mentions: [], displayIds: [validLead] };
  }
  return { mode: "none", mentions: [], displayIds: [] };
}

/** Collapse active working deliveries into one line unless something needs user intervention. */
export function thinkingState(open: readonly GroupDelivery[]): ThinkingSummary {
  const working = open.filter((d) => WORKING_DELIVERY.has(d.status));
  const botIds: string[] = [];
  for (const delivery of working) {
    if (!botIds.includes(delivery.botId)) botIds.push(delivery.botId);
  }
  const hasStuck = open.some((d) => !WORKING_DELIVERY.has(d.status) && !(d.stage === "summary" && d.status === "waiting"));
  const summarizing = working.length > 0 && working.every((d) => d.stage === "summary");
  return {
    collapsible: working.length > 0 && !hasStuck,
    summarizing,
    botIds,
  };
}

/** Show 「交给 [成员…]」 and optional 「再碰一轮」 only under the latest untouched summary. */
export function summaryActionState(input: {
  messages: readonly GroupMessage[];
  deliveries: readonly GroupDelivery[];
  open: readonly GroupDelivery[];
  memberIds: readonly string[];
  leadId: string | null;
  archived: boolean;
  atLatest: boolean;
  canDiscuss?: boolean;
}): SummaryActionsPlan | null {
  if (input.archived || !input.atLatest) return null;
  let summaryIndex = -1;
  for (let i = input.messages.length - 1; i >= 0; i -= 1) {
    if (input.messages[i].part === "summary") {
      summaryIndex = i;
      break;
    }
  }
  if (summaryIndex < 0) return null;
  const summary = input.messages[summaryIndex];
  for (let i = summaryIndex + 1; i < input.messages.length; i += 1) {
    if (!input.messages[i].senderId) return null;
  }
  if (input.open.some((d) => d.rootId === summary.rootId || DISCUSS_STAGES.has(d.stage))) return null;

  const isSecondRound =
    input.messages.some((m) => m.rootId === summary.rootId && (m.discuss === "respond" || m.part === "respond")) ||
    input.deliveries.some((d) => d.rootId === summary.rootId && d.stage === "respond");
  const alreadyResponded = input.messages.some((m) => m.quoteId === summary.id && m.discuss === "respond");
  const memberSet = new Set(input.memberIds);
  const canSpeak = (id: string) => memberSet.has(id) && id !== input.leadId;
  const opinionDeliveries = input.deliveries.filter((d) => d.rootId === summary.rootId && d.stage === "opinion");
  const hasActiveSpeaker = opinionDeliveries.length > 0
    ? opinionDeliveries.some((d) => d.status === "done" && canSpeak(d.botId))
    : input.messages.some((m) => m.rootId === summary.rootId && m.part === "opinion" && !!m.senderId && canSpeak(m.senderId));
  const canRespond = input.canDiscuss === true && !isSecondRound && !alreadyResponded && hasActiveSpeaker;

  const others = input.memberIds.filter((id) => id !== input.leadId);
  const handoffIds = input.leadId && memberSet.has(input.leadId)
    ? [...others.slice(0, SUMMARY_PICK_LIMIT - 1), input.leadId, ...others.slice(SUMMARY_PICK_LIMIT - 1)]
    : others;
  if (!handoffIds.length && !canRespond) return null;
  return { summaryId: summary.id, canRespond, handoffIds };
}

export function handoffContent(botName: string): string {
  const clean = botName.trim();
  return clean ? `@${clean} ${HANDOFF_MESSAGE}` : HANDOFF_MESSAGE;
}

export function cleanGroupPreview(text: string): string {
  return text.replace(/^\s*(?:#{1,6}\s+|>\s?)/gm, "").replace(/\*\*|`+/g, "").replace(/\s+/g, " ").trim();
}
