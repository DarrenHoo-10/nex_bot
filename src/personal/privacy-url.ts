export const DEFAULT_PRIVACY_URL = "https://bot.nexorai.com.cn/privacy.html";

/**
 * Returns `<origin>/privacy.html` only when `origin` (or `location.origin`) is a
 * valid HTTPS Core origin; HTTP, synthetic Android `.nexbot.invalid`, empty, or
 * invalid origins always fall back to the hosted HTTPS privacy policy.
 */
export function privacyPolicyUrl(origin?: string | null): string {
  const candidate = typeof origin === "string" && origin.trim()
    ? origin.trim()
    : (typeof location !== "undefined" ? location.origin : "");
  if (candidate) {
    try {
      const parsed = new URL(candidate);
      if (parsed.protocol === "https:" && !parsed.username && !parsed.password && !parsed.hostname.endsWith(".nexbot.invalid")) {
        return `${parsed.origin}/privacy.html`;
      }
    } catch { /* fallback */ }
  }
  return DEFAULT_PRIVACY_URL;
}
