export const NICKNAME_MAX_LENGTH = 32;
export const NICKNAME_MONTHLY_LIMIT = 3;
export const NICKNAME_WINDOW_MS = 30 * 24 * 60 * 60_000;
export const DEFAULT_NICKNAME_FALLBACK = "NexorAI 用户";

const PLACEHOLDER_NAMES = new Set(["owner"]);
// Strict practical email pattern: single `@`, non-whitespace local part without `@`,
// and a dotted ASCII domain with valid labels and >=2-letter TLD.
const STRICT_EMAIL_RE = /^[^\s@]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$/;

function isControlCode(code: number): boolean {
  return (code >= 0 && code <= 0x1f) || code === 0x7f;
}

function hasControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    if (isControlCode(value.charCodeAt(i))) return true;
  }
  return false;
}

function stripControlChars(value: string): string {
  let out = "";
  for (let i = 0; i < value.length; i++) {
    out += isControlCode(value.charCodeAt(i)) ? " " : value[i];
  }
  return out;
}

export interface UserNicknameQuota {
  used: number;
  limit: number;
  remaining: number;
  resetAt: number | null;
  window: "month";
}

export interface UserProfile {
  nickname: string;
  isCustom: boolean;
  version: number;
  quota: UserNicknameQuota;
  needsNickname?: boolean;
  suggestedNickname?: string;
}

function clampCodePoints(value: string, max: number): string {
  const chars = Array.from(value);
  return chars.length <= max ? value : chars.slice(0, max).join("");
}

function sanitizeCandidate(value: string): string {
  const cleaned = stripControlChars(value).replace(/\s+/g, " ").trim();
  return clampCodePoints(cleaned, NICKNAME_MAX_LENGTH).trim();
}

/** Filters placeholder/email values and clamps an onboarding nickname suggestion to NICKNAME_MAX_LENGTH. */
export function sanitizeSuggestedNickname(value: string | null | undefined): string {
  if (typeof value !== "string") return "";
  const raw = value.trim();
  if (!raw || looksLikeEmail(raw)) return "";
  const cleaned = sanitizeCandidate(raw);
  if (!cleaned || looksLikeEmail(cleaned)) return "";
  if (PLACEHOLDER_NAMES.has(cleaned.toLowerCase()) || cleaned === DEFAULT_NICKNAME_FALLBACK) return "";
  return cleaned;
}

export function looksLikeEmail(value: string | null | undefined): boolean {
  if (typeof value !== "string") return false;
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > 254 || hasControlChar(trimmed)) return false;
  return STRICT_EMAIL_RE.test(trimmed);
}

/** Extracts the trimmed prefix before `@` from a valid email address, clamped to NICKNAME_MAX_LENGTH. */
export function emailLocalPart(value: string | null | undefined): string {
  if (!looksLikeEmail(value)) return "";
  const trimmed = value!.trim();
  return sanitizeCandidate(trimmed.slice(0, trimmed.indexOf("@")));
}

/**
 * Derives a default nickname when the user has not set a custom nickname:
 * - If `displayName` is a valid email address (`looksLikeEmail`), take the part before `@`.
 * - Else if `displayName` is a non-empty, non-placeholder name (including strings like `研发 @ 2026` or `team@`), preserve it.
 * - Else if `email` is a valid email address, take the part before `@`.
 * - Else fall back to a reasonable default (`NexorAI 用户`).
 */
export function defaultNicknameFromIdentity(input: {
  displayName?: string | null;
  email?: string | null;
  fallback?: string;
}): string {
  const fallback = input.fallback ? sanitizeCandidate(input.fallback) || DEFAULT_NICKNAME_FALLBACK : DEFAULT_NICKNAME_FALLBACK;
  const rawDisplay = typeof input.displayName === "string" ? input.displayName.trim() : "";
  if (rawDisplay) {
    if (looksLikeEmail(rawDisplay)) {
      const prefix = emailLocalPart(rawDisplay);
      if (prefix) return prefix;
    } else if (!PLACEHOLDER_NAMES.has(rawDisplay.toLowerCase())) {
      const cleaned = sanitizeCandidate(rawDisplay);
      if (cleaned) return cleaned;
    }
  }
  const fromEmail = emailLocalPart(input.email);
  if (fromEmail) return fromEmail;
  return fallback;
}

/** Validates user-submitted custom nickname input. */
export function parseNicknameInput(value: unknown): string {
  if (typeof value !== "string") throw new Error("请输入有效昵称");
  if (hasControlChar(value)) throw new Error("昵称不能包含换行或控制字符");
  const trimmed = value.trim();
  if (!trimmed) throw new Error("昵称不能为空");
  if (Array.from(trimmed).length > NICKNAME_MAX_LENGTH) {
    throw new Error(`昵称不能超过 ${NICKNAME_MAX_LENGTH} 个字符`);
  }
  return trimmed;
}

export function formatNicknameResetDate(resetAt: number | null | undefined): string {
  if (typeof resetAt !== "number" || !Number.isFinite(resetAt) || resetAt <= 0) return "";
  try {
    return new Date(resetAt).toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
  } catch {
    return "";
  }
}

export function nicknameLimitErrorMessage(quota: Pick<UserNicknameQuota, "limit" | "resetAt">): string {
  const reset = formatNicknameResetDate(quota.resetAt);
  return reset
    ? `每月最多修改 ${quota.limit} 次昵称，本月次数已用完，可在 ${reset} 后再试`
    : `每月最多修改 ${quota.limit} 次昵称，本月次数已用完`;
}
