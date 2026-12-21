import type { ReminderInterests } from "../../shared/knowledge-reminders.ts";
import { IdentityError } from "./identity-provider.ts";
import { sensitivityOf } from "./memory-scope.ts";
import { looksSecret } from "../../shared/secrets.ts";

export const normalize = (value: string) => value.normalize("NFKC").toLowerCase().replace(/\s+/gu, " ").trim();

function validTerm(term: string) {
  const length = [...term].length;
  return length >= 2 && length <= 40 && /[\p{L}\p{N}]/u.test(term) && !looksSecret(term);
}

export function reminderKeywords(value: unknown): string {
  if (typeof value !== "string" || value.length > 2048) throw new IdentityError(400, "提醒关键词格式无效");
  const unique = new Map<string, string>();
  for (const raw of value.split(/[,，、;；\r\n]/u)) {
    const term = raw.trim();
    if (!term) continue;
    if (!validTerm(normalize(term))) throw new IdentityError(400, "每个关键词需包含文字或数字，长度为 2 到 40 个字符，请勿填写密钥");
    unique.set(normalize(term), term);
  }
  if (unique.size > 12) throw new IdentityError(400, "每组最多填写 12 个关键词");
  return Array.from(unique.values()).join("，");
}

// Literal title matching only. Don't turn a short interest like AI into a match for "Mail".
export function mentions(title: string, term: string) {
  const word = /[a-z0-9]/;
  for (let i = title.indexOf(term); i >= 0; i = title.indexOf(term, i + 1)) {
    if (word.test(term[0]) && word.test(title[i - 1] ?? "")) continue;
    if (word.test(term[term.length - 1]) && word.test(title[i + term.length] ?? "")) continue;
    return true;
  }
  return false;
}

type Signal = { title: string; kind: "review" | "chapter" | "todo"; priority?: string; overdue?: boolean };

export function reminderPriority(options: ReminderInterests, residentTitles: string[]) {
  const focus = options.focus.split("，").filter(Boolean).map(normalize);
  const mute = options.muted.split("，").filter(Boolean).map(normalize);
  const topics = options.useTopics ? residentTitles.map(normalize).filter(validTerm) : [];

  return ({ title, kind, priority, overdue }: Signal) => {
    const key = normalize(title);
    // Prefer over-suppressing a substring to missing a user's explicit veto.
    if (mute.some(term => key.includes(term))) return { high: false, muted: true, rank: 0, why: "已静音" };
    const match = focus.some(term => mentions(key, term)) ? "重点关键词"
      : topics.some(term => mentions(key, term)) ? "常驻主题" : "";
    const important = priority === "高";
    const actionable = kind !== "todo" || overdue === true;
    const high = important || (!!match && actionable && priority !== "低");
    const why = [important ? "高优先级" : priority === "低" ? "低优先级" : "", match, overdue ? "已逾期" : ""]
      .filter(Boolean).join(" · ");
    return { high, muted: false, why,
      rank: (high ? 100 : 0) + (important ? 20 : 0) + (match ? 10 : 0) + (overdue ? 4 : 0) + (kind === "review" ? 2 : 0) };
  };
}

export function safeResidentTitle(title: string) {
  return validTerm(normalize(title)) && sensitivityOf(null, title) === "normal";
}
