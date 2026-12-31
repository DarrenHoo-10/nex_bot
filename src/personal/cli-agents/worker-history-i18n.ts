// Reads worker-history organizer copy from src/locales following the repository locale registry.
import { en, locales, type LocaleKey, type LocalePack } from "../../locales";

function resolvePack(tag: string): LocalePack {
  let candidate = tag.trim().toLowerCase();
  while (candidate) {
    if (Object.hasOwn(locales, candidate)) return locales[candidate];
    const dash = candidate.lastIndexOf("-");
    if (dash < 0) break;
    candidate = candidate.slice(0, dash);
  }
  return locales.zh ?? en;
}

export function workerHistoryLocaleTag(lang = typeof document === "undefined" ? "" : document.documentElement.lang): string {
  return lang.trim() || "zh-CN";
}

export function workerHistoryText(
  key: LocaleKey,
  params?: Record<string, string | number>,
  lang = typeof document === "undefined" ? "" : document.documentElement.lang,
): string {
  const pack = resolvePack(lang);
  const template = pack[key] ?? en[key];
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) =>
    Object.hasOwn(params, name) ? String(params[name]) : match,
  );
}

/** Formats an epoch-ms timestamp concisely for the organizer list. */
export function formatWorkerHistoryTime(
  timestampMs: number,
  nowMs = Date.now(),
  lang = typeof document === "undefined" ? "" : document.documentElement.lang,
): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) return "";
  const diff = nowMs - timestampMs;
  if (diff >= 0 && diff < 60_000) return workerHistoryText("workerHistory.justNow", undefined, lang);
  if (diff >= 0 && diff < 3_600_000) {
    return workerHistoryText("workerHistory.minutesAgo", { minutes: Math.max(1, Math.floor(diff / 60_000)) }, lang);
  }
  if (diff >= 0 && diff < 86_400_000) {
    return workerHistoryText("workerHistory.hoursAgo", { hours: Math.max(1, Math.floor(diff / 3_600_000)) }, lang);
  }
  if (diff >= 0 && diff < 7 * 86_400_000) {
    return workerHistoryText("workerHistory.daysAgo", { days: Math.max(1, Math.floor(diff / 86_400_000)) }, lang);
  }
  const date = new Date(timestampMs);
  const now = new Date(nowMs);
  const sameYear = date.getFullYear() === now.getFullYear();
  try {
    return date.toLocaleString(
      workerHistoryLocaleTag(lang),
      sameYear
        ? { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" }
        : { year: "numeric", month: "numeric", day: "numeric" },
    );
  } catch {
    return date.toISOString().slice(0, 10);
  }
}
