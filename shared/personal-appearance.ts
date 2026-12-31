// Keep the original hash slots and retired account portraits stable as the picker grows.
const defaultPlushIds = ["blue", "green", "apricot", "iris", "petal", "slate"] as const;
export const plushIds = [...defaultPlushIds, "gold", "lagoon", "berry"] as const;
export type PlushId = typeof plushIds[number];
/** Official marks of connected external bots; assigned when pairing, never offered as a choice. */
export const externalAvatarIds = ["grok", "muse", "dot"] as const;
export type ExternalAvatarId = typeof externalAvatarIds[number];

export const CUSTOM_AVATAR_MAX_BYTES = 10 * 1024 * 1024;
export const CUSTOM_AVATAR_PREFIX = "/api/bots/avatars/";
export const CUSTOM_AVATAR_ID_PATTERN = /^[A-Za-z0-9_-]{8,64}$/;
export const CUSTOM_AVATAR_MIMES = ["image/png", "image/jpeg", "image/webp", "image/gif"] as const;
export type CustomAvatarMime = typeof CUSTOM_AVATAR_MIMES[number];

export function customAvatarMime(b: Uint8Array): CustomAvatarMime | undefined {
  if (b.length >= 8 && [137, 80, 78, 71, 13, 10, 26, 10].every((v, i) => b[i] === v)) return "image/png";
  if (b.length >= 3 && b[0] === 0xff && b[1] === 0xd8 && b[2] === 0xff) return "image/jpeg";
  if (b.length >= 12 && b[0] === 0x52 && b[1] === 0x49 && b[2] === 0x46 && b[3] === 0x46 && b[8] === 0x57 && b[9] === 0x45 && b[10] === 0x42 && b[11] === 0x50) return "image/webp";
  if (b.length >= 6 && b[0] === 0x47 && b[1] === 0x49 && b[2] === 0x46 && b[3] === 0x38 && (b[4] === 0x37 || b[4] === 0x39) && b[5] === 0x61) return "image/gif";
  return undefined;
}

export function customAvatarUrl(id: string): string {
  return `${CUSTOM_AVATAR_PREFIX}${encodeURIComponent(id)}`;
}

export function customAvatarId(pathname: string): string | undefined {
  if (!pathname.startsWith(CUSTOM_AVATAR_PREFIX)) return undefined;
  const raw = pathname.slice(CUSTOM_AVATAR_PREFIX.length);
  return CUSTOM_AVATAR_ID_PATTERN.test(raw) ? raw : undefined;
}

export type Appearance = { kind: "plush"; id: PlushId } | { kind: "external"; id: ExternalAvatarId } | { kind: "custom"; id: string };

export const userPortraits = [
  { id: "shades", name: "墨镜" },
  { id: "cap", name: "蓝帽" },
  { id: "hoops", name: "金环" },
  { id: "beanie", name: "红帽" },
  { id: "breeze", name: "晚风" },
  { id: "beat", name: "节拍" },
] as const;
export type UserPreset = typeof userPortraits[number];
export type UserAppearance = { kind: "preset"; id: UserPreset["id"] } | { kind: "custom"; id: string };

export interface UserAvatarPreference {
  appearance: UserAppearance;
  animated: boolean;
  version: number;
}

export function parseUserAppearance(value: unknown): UserAppearance {
  if (value && typeof value === "object" && "kind" in value && value.kind === "preset" && "id" in value) {
    const preset = userPortraits.find(item => item.id === value.id);
    if (preset) return { kind: "preset", id: preset.id };
  }
  if (value && typeof value === "object" && "kind" in value && value.kind === "custom" && "id" in value &&
      typeof value.id === "string" && CUSTOM_AVATAR_ID_PATTERN.test(value.id)) return { kind: "custom", id: value.id };
  throw new Error("请选择有效的头像");
}

// Only persisted drafts may use retired IDs. Never accept them as a new choice.
export function storedUserAppearance(value: unknown): UserAppearance {
  if (value && typeof value === "object" && "kind" in value && "id" in value && typeof value.id === "string") {
    const previous: readonly string[] = value.kind === "plush" ? defaultPlushIds
      : value.kind === "preset" ? ["star", "knot", "orbit", "bloom", "heart", "chrome", "fox", "frog", "shiba", "cat", "bunny", "bear"] : [];
    const index = previous.indexOf(value.id);
    if (index >= 0) return { kind: "preset", id: userPortraits[index % userPortraits.length].id };
  }
  return parseUserAppearance(value);
}

function stableSlot(key: string, count: number) {
  let seed = 0;
  for (let i = 0; i < key.length; i++) seed = (seed * 31 + key.charCodeAt(i)) >>> 0;
  return seed % count;
}

export function defaultUserAppearance(coreId: string): UserAppearance {
  return { kind: "preset", id: userPortraits[stableSlot(coreId, userPortraits.length)].id };
}

export function defaultAppearance(botId = "", firstId = ""): Appearance {
  if (!botId || botId === firstId) return { kind: "plush", id: "blue" };
  return { kind: "plush", id: defaultPlushIds[stableSlot(botId, defaultPlushIds.length)] };
}

/** Stable default-color anchor: earliest-created Bot, unaffected by main-Bot pinning at the top of the list. */
export function firstCreatedBotId(bots?: readonly { id?: unknown; created_at?: unknown }[]): string {
  if (!bots?.length) return "";
  let bestId = String(bots[0]?.id ?? "");
  let bestAt = Number.POSITIVE_INFINITY;
  let sawTimestamp = false;
  for (const bot of bots) {
    const raw = bot?.created_at;
    const at = typeof raw === "number" ? raw : typeof raw === "string" && raw.trim() !== "" ? Number(raw) : NaN;
    if (!Number.isFinite(at)) continue;
    const botId = String(bot.id ?? "");
    if (!sawTimestamp || at < bestAt || (at === bestAt && botId < bestId)) {
      sawTimestamp = true;
      bestAt = at;
      bestId = botId;
    }
  }
  return bestId;
}

export function parseAppearance(value: unknown): Appearance {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("头像配置无效");
  const data = value as Record<string, unknown>;
  if (data.kind === "plush" && plushIds.some(id => id === data.id)) return { kind: "plush", id: data.id as PlushId };
  if (data.kind === "external" && externalAvatarIds.some(id => id === data.id)) return { kind: "external", id: data.id as ExternalAvatarId };
  if (data.kind === "custom" && typeof data.id === "string" && CUSTOM_AVATAR_ID_PATTERN.test(data.id)) return { kind: "custom", id: data.id };
  throw new Error("请选择有效的头像");
}
