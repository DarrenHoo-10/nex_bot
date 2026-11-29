export const companionShapes = ["soft", "bean", "pebble", "bud"] as const;
export const companionColors = ["teal", "ink", "blue", "clay", "plum"] as const;
export const portraitIds = ["fox", "owl", "cat", "bear", "rabbit", "dog", "panda", "koala", "tiger", "deer", "penguin", "seal", "otter", "octopus", "frog", "robot", "astronaut", "star", "cloud", "sprout"] as const;
export const graphicAvatarIds = ["female-03", "female-04", "female-05", "female-06", "female-07", "female-12", "male-01", "male-02", "male-03", "male-04", "male-05", "male-06", "secretary-01", "secretary-02", "secretary-03"] as const;
export type GraphicAvatarId = typeof graphicAvatarIds[number];
export const qAvatarIds = ['blue-maid','orange-flower','white-dragon','purple-cat','gold-bat'] as const;
export type QAvatarId = typeof qAvatarIds[number];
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

export type Appearance =
  | { kind: "companion"; shape: typeof companionShapes[number]; color: typeof companionColors[number] }
  | { kind: "portrait"; id: typeof portraitIds[number] }
  | { kind: "graphic"; id: GraphicAvatarId }
  | { kind: "q"; id: QAvatarId }
  | { kind: "custom"; id: string };
export function defaultAppearance(botId = "", firstId = ""): Appearance {
  if (!botId || botId === firstId) return { kind: "graphic", id: "secretary-01" };
  let seed = 0;
  for (const ch of botId) seed = (seed * 31 + ch.charCodeAt(0)) >>> 0;
  return { kind: "companion", shape: companionShapes[seed % 4], color: companionColors[Math.floor(seed / 4) % 5] };
}

export function parseAppearance(value: unknown): Appearance {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("头像配置无效");
  const data = value as Record<string, unknown>;
  if(data.kind==='q' && qAvatarIds.some(id=>id===data.id)) return {kind:'q',id:data.id as QAvatarId};
  if (data.kind === "companion" && companionShapes.some((s) => s === data.shape) && companionColors.some((c) => c === data.color)) return { kind: "companion", shape: data.shape as typeof companionShapes[number], color: data.color as typeof companionColors[number] };
  if (data.kind === "portrait" && portraitIds.some((id) => id === data.id)) return { kind: "portrait", id: data.id as typeof portraitIds[number] };
  if (data.kind === "graphic" && graphicAvatarIds.some((id) => id === data.id)) return { kind: "graphic", id: data.id as GraphicAvatarId };
  if (data.kind === "custom" && typeof data.id === "string" && CUSTOM_AVATAR_ID_PATTERN.test(data.id)) return { kind: "custom", id: data.id };
  throw new Error("请选择有效的头像形状与颜色");
}
