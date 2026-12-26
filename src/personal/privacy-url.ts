export const registerUrl = "https://bot.nexorai.com.cn/#register";
export const inviteRegistrationUrl = "https://user.nexorai.com.cn/register/nexbot";
export const DEFAULT_PRIVACY_URL = "https://bot.nexorai.com.cn/privacy.html";
export const DEFAULT_TERMS_URL = "https://bot.nexorai.com.cn/terms.html";

function legalPageUrl(path: string, fallback: string, origin?: string | null): string {
  const candidate = typeof origin === "string" && origin.trim()
    ? origin.trim()
    : (typeof location !== "undefined" ? location.origin : "");
  if (candidate) {
    try {
      const parsed = new URL(candidate);
      if (parsed.protocol === "https:" && !parsed.username && !parsed.password && !parsed.hostname.endsWith(".nexbot.invalid")) {
        return `${parsed.origin}${path}`;
      }
    } catch { /* fallback */ }
  }
  return fallback;
}

/**
 * Returns `<origin>/privacy.html` only when `origin` (or `location.origin`) is a
 * valid HTTPS Core origin; HTTP, synthetic Android `.nexbot.invalid`, empty, or
 * invalid origins always fall back to the hosted HTTPS privacy policy.
 */
export function privacyPolicyUrl(origin?: string | null): string {
  return legalPageUrl("/privacy.html", DEFAULT_PRIVACY_URL, origin);
}

/**
 * Returns `<origin>/terms.html` only when `origin` (or `location.origin`) is a
 * valid HTTPS Core origin; otherwise falls back to the hosted HTTPS terms page.
 */
export function termsOfServiceUrl(origin?: string | null): string {
  return legalPageUrl("/terms.html", DEFAULT_TERMS_URL, origin);
}
