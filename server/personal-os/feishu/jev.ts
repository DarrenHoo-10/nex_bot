import { askDecision } from "../decisions.ts";
import type { CoreStore } from "../store.ts";
import type { JevAssets } from "../../decider/types.ts";

const MAX_JEV_IMAGE_BYTES = 4 * 1024 * 1024;

export interface FeishuJevCriteria {
  namedTrue?: string;
  namedFalse?: string;
  followupTrue?: string;
  followupFalse?: string;
  banterTrue?: string;
  banterFalse?: string;
}

export interface FeishuJevConfig {
  aliases: string[];
  directThreshold: number;
  banterThreshold: number;
  banterEnabled: boolean;
  jevContextCount: number;
  botContextCount: number;
  shortAckMaxLen: number;
  shortAckStopwords: string[];
  ignoreMentionOthers: boolean;
  ignoreOtherBots: boolean;
  criteria: FeishuJevCriteria;
}

export type FeishuJevConfigPatch = Partial<Omit<FeishuJevConfig, "criteria">> & {
  criteria?: FeishuJevCriteria;
};

export const DEFAULT_SHORT_ACK_STOPWORDS = [
  "好的", "收到", "哈哈", "哈哈哈", "哈哈哈哈", "ok", "好", "嗯", "嗯嗯",
  "谢谢", "666", "牛", "是的", "对", "行", "哦", "哦哦",
];

export const DEFAULT_JEV_CRITERIA: Required<FeishuJevCriteria> = {
  namedTrue: "The sender addresses the assistant by its name or alias, or explicitly directs a question, task, or instruction to the assistant.",
  namedFalse: "The sender does not name the assistant, only says generic '你' without naming the assistant, or @mentions someone else.",
  followupTrue: "Looking at `recent_messages`, the sender is following up on, responding to, or correcting what the assistant recently said.",
  followupFalse: "The sender is talking to other members, starting an unrelated topic, or has no clear link to the assistant's recent message.",
  banterTrue: "Group members are joking around, sharing memes, teasing, or riffing playfully, and a short witty remark from the assistant would fit naturally without being intrusive.",
  banterFalse: "It is a normal work discussion, serious question, private conversation between two members, factual announcement, or brief acknowledgement.",
};

export const DEFAULT_JEV_CONFIG: FeishuJevConfig = {
  aliases: [],
  directThreshold: 0.35,
  banterThreshold: 0.81,
  banterEnabled: true,
  jevContextCount: 5,
  botContextCount: 8,
  shortAckMaxLen: 2,
  shortAckStopwords: [...DEFAULT_SHORT_ACK_STOPWORDS],
  ignoreMentionOthers: true,
  ignoreOtherBots: true,
  criteria: { ...DEFAULT_JEV_CRITERIA },
};

function clampNumber(value: unknown, min: number, max: number, fallback: number): number {
  const n = typeof value === "number" ? value : typeof value === "string" && value.trim() !== "" ? Number(value) : NaN;
  if (!Number.isFinite(n)) return fallback;
  return Math.max(min, Math.min(max, n));
}

function cleanStringList(raw: unknown, maxItems: number, maxLen: number): string[] | undefined {
  if (raw === undefined) return undefined;
  const arr = Array.isArray(raw) ? raw : typeof raw === "string" ? raw.split(/[,，、\n\r]+/) : null;
  if (!arr) return undefined;
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of arr) {
    const clean = String(item ?? "").trim().slice(0, maxLen);
    if (!clean) continue;
    const key = clean.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(clean);
    if (out.length >= maxItems) break;
  }
  return out;
}

export function sanitizeJevPatch(raw: unknown): FeishuJevConfigPatch {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const obj = raw as Record<string, unknown>;
  const patch: FeishuJevConfigPatch = {};
  const aliases = cleanStringList(obj.aliases, 20, 40);
  if (aliases !== undefined) patch.aliases = aliases;
  if (obj.directThreshold !== undefined) patch.directThreshold = clampNumber(obj.directThreshold, 0.05, 0.99, DEFAULT_JEV_CONFIG.directThreshold);
  if (obj.banterThreshold !== undefined) patch.banterThreshold = clampNumber(obj.banterThreshold, 0.05, 1, DEFAULT_JEV_CONFIG.banterThreshold);
  if (typeof obj.banterEnabled === "boolean") patch.banterEnabled = obj.banterEnabled;
  if (obj.jevContextCount !== undefined) patch.jevContextCount = Math.round(clampNumber(obj.jevContextCount, 1, 20, DEFAULT_JEV_CONFIG.jevContextCount));
  if (obj.botContextCount !== undefined) patch.botContextCount = Math.round(clampNumber(obj.botContextCount, 1, 30, DEFAULT_JEV_CONFIG.botContextCount));
  if (obj.shortAckMaxLen !== undefined) patch.shortAckMaxLen = Math.round(clampNumber(obj.shortAckMaxLen, 0, 10, DEFAULT_JEV_CONFIG.shortAckMaxLen));
  const stopwords = cleanStringList(obj.shortAckStopwords, 80, 24);
  if (stopwords !== undefined) patch.shortAckStopwords = stopwords;
  if (typeof obj.ignoreMentionOthers === "boolean") patch.ignoreMentionOthers = obj.ignoreMentionOthers;
  if (typeof obj.ignoreOtherBots === "boolean") patch.ignoreOtherBots = obj.ignoreOtherBots;
  if (obj.criteria && typeof obj.criteria === "object" && !Array.isArray(obj.criteria)) {
    const c = obj.criteria as Record<string, unknown>;
    const criteria: FeishuJevCriteria = {};
    for (const key of ["namedTrue", "namedFalse", "followupTrue", "followupFalse", "banterTrue", "banterFalse"] as const) {
      if (typeof c[key] === "string" && c[key].trim()) criteria[key] = c[key].trim().slice(0, 400);
    }
    if (Object.keys(criteria).length > 0) patch.criteria = criteria;
  }
  return patch;
}

export function resolveJevConfig(globalRaw?: unknown, groupRaw?: unknown): FeishuJevConfig {
  const g = sanitizeJevPatch(globalRaw);
  const o = sanitizeJevPatch(groupRaw);
  return {
    aliases: o.aliases ?? g.aliases ?? [],
    directThreshold: o.directThreshold ?? g.directThreshold ?? DEFAULT_JEV_CONFIG.directThreshold,
    banterThreshold: o.banterThreshold ?? g.banterThreshold ?? DEFAULT_JEV_CONFIG.banterThreshold,
    banterEnabled: o.banterEnabled ?? g.banterEnabled ?? DEFAULT_JEV_CONFIG.banterEnabled,
    jevContextCount: o.jevContextCount ?? g.jevContextCount ?? DEFAULT_JEV_CONFIG.jevContextCount,
    botContextCount: o.botContextCount ?? g.botContextCount ?? DEFAULT_JEV_CONFIG.botContextCount,
    shortAckMaxLen: o.shortAckMaxLen ?? g.shortAckMaxLen ?? DEFAULT_JEV_CONFIG.shortAckMaxLen,
    shortAckStopwords: o.shortAckStopwords ?? g.shortAckStopwords ?? [...DEFAULT_SHORT_ACK_STOPWORDS],
    ignoreMentionOthers: o.ignoreMentionOthers ?? g.ignoreMentionOthers ?? DEFAULT_JEV_CONFIG.ignoreMentionOthers,
    ignoreOtherBots: o.ignoreOtherBots ?? g.ignoreOtherBots ?? DEFAULT_JEV_CONFIG.ignoreOtherBots,
    criteria: {
      ...DEFAULT_JEV_CRITERIA,
      ...g.criteria,
      ...o.criteria,
    },
  };
}

export function startsWithAlias(content: string, names: readonly string[]): boolean {
  const trimmed = content.trim();
  if (!trimmed) return false;
  const lower = trimmed.toLowerCase();
  for (const rawName of names) {
    const name = rawName.trim();
    if (!name) continue;
    const prefix = name.toLowerCase();
    if (!lower.startsWith(prefix)) continue;
    const rest = trimmed.slice(name.length);
    if (!rest || /^[\s,，.。:：!！?？~～、；;（(「“"'-]/.test(rest)) return true;
  }
  return false;
}

export function isShortAck(content: string, config: FeishuJevConfig): boolean {
  const trimmed = content.trim();
  if (!trimmed) return true;
  const cleaned = trimmed.replace(/[。！!？?~～.…,\s，]+$/g, "");
  if (!cleaned) return true;
  if ([...cleaned].length <= config.shortAckMaxLen) return true;
  const lower = cleaned.toLowerCase();
  return config.shortAckStopwords.some((word) => word.toLowerCase() === lower);
}

export interface PreGateInput {
  isSelf: boolean;
  isOtherBot: boolean;
  mentionedBot: boolean;
  mentionedOthers: boolean;
  isReplyToBot: boolean;
  recentAssistant?: boolean;
  text: string;
  hasImage: boolean;
  botNames: string[];
  config: FeishuJevConfig;
}

export type PreGateAllowReason = "mention" | "reply_to_bot" | "name_prefix";
export type PreGateIgnoreReason = "self_message" | "other_bot" | "mention_other" | "short_ack";

export type PreGateResult =
  | { decision: "allow"; reason: PreGateAllowReason }
  | { decision: "ignore"; reason: PreGateIgnoreReason }
  | { decision: "jev" };

/** Deterministic code-first gate before asking TypeSafe Jev. */
export function evaluatePreGate(input: PreGateInput): PreGateResult {
  if (input.isSelf) return { decision: "ignore", reason: "self_message" };
  if (input.isOtherBot && input.config.ignoreOtherBots) return { decision: "ignore", reason: "other_bot" };
  if (input.mentionedBot) return { decision: "allow", reason: "mention" };
  if (input.config.ignoreMentionOthers && input.mentionedOthers && !input.isReplyToBot) {
    return { decision: "ignore", reason: "mention_other" };
  }
  if (input.isReplyToBot) return { decision: "allow", reason: "reply_to_bot" };
  if (startsWithAlias(input.text, input.botNames)) return { decision: "allow", reason: "name_prefix" };
  if (!input.hasImage && !input.recentAssistant && isShortAck(input.text, input.config)) return { decision: "ignore", reason: "short_ack" };
  return { decision: "jev" };
}

const recipients = {
  assistant: "The sender addresses this assistant or continues an exchange with it.",
  group: "An invitation, joke, or update shared with the group as a whole.",
  others: "An exchange directed specifically at other participants, including an unmentioned person identified by a quote or the recent conversation.",
  unclear: "The available context does not establish the audience.",
} as const;

export type JevRecipient = keyof typeof recipients;

export interface JevAssessment {
  named: number;
  followup: number;
  banter: number;
  needsAnswer: number;
  wantsSilence: number;
  recipient: { value: JevRecipient; probability: number };
}

export type JevWakeReason =
  | PreGateAllowReason
  | "named"
  | "followup"
  | "addressed"
  | "group_help"
  | "banter";

export type JevIgnoreReason =
  | "no_reply_requested"
  | "other_participants"
  | "below_threshold";

export type JevWakeDecision =
  | { wake: true; reason: JevWakeReason }
  | { wake: false; reason: JevIgnoreReason };

/** Truth-table wake decision in code from Jev's calibrated probabilities. */
export function decideGroupWake(
  scores: JevAssessment,
  config: FeishuJevConfig,
  explicit?: PreGateAllowReason,
): JevWakeDecision {
  if (scores.wantsSilence >= 0.85 && scores.needsAnswer < 0.35) {
    return { wake: false, reason: "no_reply_requested" };
  }
  if (explicit) {
    return { wake: true, reason: explicit };
  }
  const { recipient } = scores;
  if (recipient.value === "others" && recipient.probability >= 0.65) {
    return { wake: false, reason: "other_participants" };
  }
  if (Math.max(scores.named, scores.followup) >= config.directThreshold) {
    return { wake: true, reason: scores.named >= scores.followup ? "named" : "followup" };
  }
  if (recipient.value === "assistant" && recipient.probability >= Math.max(0.7, config.directThreshold)) {
    return { wake: true, reason: "addressed" };
  }
  const openToGroup = recipient.value === "group" && recipient.probability >= 0.65;
  if (openToGroup && scores.needsAnswer >= 0.8) {
    return { wake: true, reason: "group_help" };
  }
  if (config.banterEnabled && scores.banter >= config.banterThreshold) {
    return { wake: true, reason: "banter" };
  }
  return { wake: false, reason: "below_threshold" };
}

export interface JevMessageContextItem {
  sender: string;
  is_assistant: boolean;
  text: string;
  mentions: string[];
  has_image: boolean;
}

export interface JevJudgeInput {
  groupName: string;
  assistantName: string;
  aliases: string[];
  recentMessages: JevMessageContextItem[];
  currentMessage: {
    sender: string;
    text: string;
    mentions: string[];
    is_reply_to_assistant: boolean;
    addressed_explicitly?: boolean;
    quoted_text?: string;
    has_image: boolean;
  };
  image?: { bytes: Buffer; mime: string };
  config: FeishuJevConfig;
}

export type JevDeciderFn = (input: JevJudgeInput) => Promise<JevAssessment>;

/** The context is shared by all judgments within one System One request. */
export function buildJevGatePayload(input: JevJudgeInput) {
  const criteria = { ...DEFAULT_JEV_CRITERIA, ...input.config.criteria };
  let assets: JevAssets | undefined;
  let imageRef: string | undefined;
  if (input.image && input.image.bytes.length > 0 && input.image.bytes.length <= MAX_JEV_IMAGE_BYTES) {
    const format = input.image.mime === "image/png" ? "png" : input.image.mime === "image/jpeg" ? "jpeg" : undefined;
    if (format) {
      imageRef = "current_image";
      assets = {
        [imageRef]: {
          type: "image",
          format,
          data_base64: input.image.bytes.toString("base64"),
        },
      };
    }
  }
  const state = {
    group_name: input.groupName,
    assistant: {
      name: input.assistantName,
      aliases: input.aliases,
    },
    recent_messages: input.recentMessages,
    current_message: {
      ...input.currentMessage,
      ...(imageRef ? { image: imageRef } : {}),
    },
  };
  const questions = {
    recipient: { type: "choice", instructions: "Who is the current message directed to? Use the quoted message, mentions, speaker names and recent turns.", options: recipients },
    wantsSilence: {
      type: "yesno",
      instructions: "Does the sender explicitly request no response at all from the assistant?",
      criteria: { yes:"No acknowledgement is wanted, even if the assistant was mentioned.", no:"An ordinary update, a request for help, or a request to acknowledge with a reaction or sticker instead of text." },
    },
    needsAnswer: {
      type: "yesno",
      instructions: "Is the assistant being asked for an answer, correction, clarification or action? Consider the addressee, quoted message and thread. A joking tone does not cancel a request. A short reply can answer the assistant’s question and require it to continue its task.",
      criteria: { yes:"Someone expects substantive help or continuation from this assistant or explicitly invites the group to help.", no:"A purely social acknowledgement, people talking among themselves, or an announcement." },
    },
    named: {
      type: "yesno",
      instructions: "Is `current_message` directly naming, calling, or giving an instruction or question to `assistant`?",
      criteria: {
        yes:criteria.namedTrue,
        no:criteria.namedFalse,
      },
    },
    followup: {
      type: "yesno",
      instructions: "Given `recent_messages`, is `current_message` continuing or responding to `assistant`'s recent message?",
      criteria: {
        yes:criteria.followupTrue,
        no:criteria.followupFalse,
      },
    },
    banter: {
      type: "yesno",
      instructions: "Even though nobody called `assistant`, is `current_message` an ideal playful moment for `assistant` to drop a brief humorous remark?",
      criteria: {
        yes:criteria.banterTrue,
        no:criteria.banterFalse,
      },
    },
  } as const;
  return { body: { state, assets, questions }, hasImageAsset: !!assets };
}

export async function judgeGroupMessageWithJev(store: CoreStore, input: JevJudgeInput, signal?: AbortSignal): Promise<JevAssessment> {
  const { body } = buildJevGatePayload(input);
  const result = await askDecision(store, "feishuInteraction", body, { signal });
  if (!result.ok) throw new Error(`Jev: ${result.reason}`);
  const { named, followup, banter, needsAnswer, wantsSilence, recipient } = result.answers;
  return {
    named: named.p,
    followup: followup.p,
    banter: banter.p,
    needsAnswer: needsAnswer.p,
    wantsSilence: wantsSilence.p,
    recipient: { value: recipient.choice, probability: recipient.pTop },
  };
}
