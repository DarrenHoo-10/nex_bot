// Reads group board copy from src/locales following the repository locale registry.
import { en, locales, type LocaleKey, type LocalePack } from "../locales";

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

export function boardLocaleTag(lang = typeof document === "undefined" ? "" : document.documentElement.lang): string {
  return lang.trim() || "zh-CN";
}

export function boardText(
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
