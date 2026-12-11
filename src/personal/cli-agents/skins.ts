// NexAgent visual skins, persisted locally under `nexagent.skin`.
// Each skin defines cohesive light and dark tokens in `theme.css` under `[data-na-skin="..."]`.

export type NexAgentSkinId = "atelier" | "prism" | "studio" | "amber" | "cobalt";

export interface NexAgentSkinMeta {
  id: NexAgentSkinId;
  label: string;
  swatches: readonly [string, string, string];
}

export const NEXAGENT_SKINS: readonly NexAgentSkinMeta[] = [
  { id: "atelier", label: "暖石极简", swatches: ["#faf9f5", "#1c1917", "#c96442"] },
  { id: "prism", label: "棱镜黑曜", swatches: ["#16171d", "#6e62e8", "#34d399"] },
  { id: "studio", label: "翡翠工作室", swatches: ["#151817", "#1e7a5c", "#d5e8df"] },
  { id: "amber", label: "暖金工坊", swatches: ["#15120e", "#c97b28", "#f3ede2"] },
  { id: "cobalt", label: "深海钴蓝", swatches: ["#101624", "#3b71e8", "#60a5fa"] },
];

export const NEXAGENT_SKIN_STORAGE_KEY = "nexagent.skin";

export function isNexAgentSkin(value: unknown): value is NexAgentSkinId {
  return value === "atelier" || value === "prism" || value === "studio" || value === "amber" || value === "cobalt";
}

export function readNexAgentSkin(): NexAgentSkinId {
  try {
    const saved = localStorage.getItem(NEXAGENT_SKIN_STORAGE_KEY);
    if (isNexAgentSkin(saved)) return saved;
  } catch {
    // Storage unavailable.
  }
  return "atelier";
}

export function writeNexAgentSkin(skin: NexAgentSkinId): void {
  try {
    localStorage.setItem(NEXAGENT_SKIN_STORAGE_KEY, skin);
  } catch {
    // Storage unavailable.
  }
}
