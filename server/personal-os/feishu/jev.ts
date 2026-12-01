import type { ProxyAgent } from "undici";

const JEV_ENDPOINT = "https://api.typesafe.ai/v1/systemone";
const JEV_MODEL = "jev-1.14.0";
const JEV_TIMEOUT_MS = 6_000;
const MAX_JEV_IMAGE_BYTES = 4 * 1024 * 1024;
let proxyAgent: ProxyAgent | undefined;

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

export function jevApiKey(): string | undefined {
  const key = process.env.TYPESAFE_API_KEY?.trim() || process.env.OMB_JEV_API_KEY?.trim();
  return key || undefined;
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
  text: string;
  hasImage: boolean;
  botNames: string[];
  config: FeishuJevConfig;
}

export type PreGateResult =
  | { decision: "allow"; reason: "mention" | "reply_to_bot" | "name_prefix" }
  | { decision: "ignore"; reason: "self_message" | "other_bot" | "mention_other" | "short_ack" }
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
  if (!input.hasImage && isShortAck(input.text, input.config)) return { decision: "ignore", reason: "short_ack" };
  return { decision: "jev" };
}

export interface JevGateScores {
  named: number;
  followup: number;
  banter: number;
}

export interface JevGateDecision {
  allow: boolean;
  reason: "named" | "followup" | "banter" | "below_threshold";
  scores: JevGateScores;
}

/** Truth-table decision in code from Jev's calibrated probabilities. */
export function evaluateJevScores(scores: JevGateScores, config: FeishuJevConfig): JevGateDecision {
  const direct = Math.max(scores.named, scores.followup);
  if (direct >= config.directThreshold) {
    return { allow: true, reason: scores.named >= scores.followup ? "named" : "followup", scores };
  }
  if (config.banterEnabled && scores.banter >= config.banterThreshold) {
    return { allow: true, reason: "banter", scores };
  }
  return { allow: false, reason: "below_threshold", scores };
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
    quoted_text?: string;
    has_image: boolean;
  };
  image?: { bytes: Buffer; mime: string };
  config: FeishuJevConfig;
}

export type JevDeciderFn = (input: JevJudgeInput) => Promise<JevGateScores>;

/** Builds one parallel System One request for named / followup / banter judgments. */
export function buildJevGatePayload(input: JevJudgeInput) {
  const criteria = { ...DEFAULT_JEV_CRITERIA, ...input.config.criteria };
  let assets: Record<string, { type: "image"; format: "jpeg" | "png"; data_base64: string }> | undefined;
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
    named: {
      type: "noul",
      instructions: "Is `current_message` directly naming, calling, or giving an instruction or question to `assistant`?",
      criteria: {
        true: criteria.namedTrue,
        false: criteria.namedFalse,
      },
    },
    followup: {
      type: "noul",
      instructions: "Given `recent_messages`, is `current_message` continuing or responding to `assistant`'s recent message?",
      criteria: {
        true: criteria.followupTrue,
        false: criteria.followupFalse,
      },
    },
    banter: {
      type: "noul",
      instructions: "Even though nobody called `assistant`, is `current_message` an ideal playful moment for `assistant` to drop a brief humorous remark?",
      criteria: {
        true: criteria.banterTrue,
        false: criteria.banterFalse,
      },
    },
  };
  return {
    body: {
      model: JEV_MODEL,
      state,
      ...(assets ? { assets } : {}),
      questions,
    },
    hasImageAsset: !!assets,
  };
}

/** Calls TypeSafe Jev once with 3 parallel noul questions. Never fakes an answer on transport/API error. */
export async function judgeGroupMessageWithJev(input: JevJudgeInput, apiKey: string, signal?: AbortSignal): Promise<JevGateScores> {
  const { body, hasImageAsset } = buildJevGatePayload(input);
  const data = await requestJev(body, apiKey, signal, hasImageAsset) as {
    answers?: Record<string, { type?: unknown; noul?: unknown } | undefined>;
  } | null;
  const readNoul = (key: keyof JevGateScores): number => {
    const answer = data?.answers?.[key];
    const value = answer?.noul;
    if (answer?.type !== "noul" || typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > 1) {
      throw new Error(`Jev 返回格式异常 (${key})`);
    }
    return value;
  };
  return { named: readNoul("named"), followup: readNoul("followup"), banter: readNoul("banter") };
}

export async function requestJev(payload: object, apiKey: string, signal?: AbortSignal, hasImageAsset = false): Promise<unknown> {
  const timeout = AbortSignal.timeout(JEV_TIMEOUT_MS);
  const combined = signal ? AbortSignal.any([signal, timeout]) : timeout;
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    Authorization: `Bearer ${apiKey}`,
    ...(hasImageAsset ? { "TypeSafe-Danger-Zone-Images": "true" } : {}),
  };
  const requestOptions = {
    method: "POST",
    signal: combined,
    redirect: "error" as const,
    headers,
    body: JSON.stringify({ model: JEV_MODEL, ...payload }),
  };
  let response: Response;
  try {
    const proxy = process.env.TYPESAFE_JEV_PROXY?.trim() || process.env.NEX_TRANSLATION_JEV_PROXY?.trim();
    if (proxy) {
      const { fetch: proxyFetch, ProxyAgent } = await import("undici");
      proxyAgent ??= new ProxyAgent(proxy);
      response = await proxyFetch(JEV_ENDPOINT, { ...requestOptions, dispatcher: proxyAgent }) as unknown as Response;
    } else {
      response = await fetch(JEV_ENDPOINT, requestOptions);
    }
  } catch (error) {
    throw new Error(timeout.aborted ? "Jev 请求超时" : `Jev 不可达: ${error instanceof Error ? error.message : "network error"}`);
  }
  if (!response.ok) {
    await response.body?.cancel();
    throw new Error(`Jev 请求失败 (HTTP ${response.status})`);
  }
  return response.json();
}
