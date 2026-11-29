// NexAgent visual skins, persisted locally under `nexagent.skin`.
// Each skin defines cohesive light and dark tokens in `stats.css` under `[data-na-skin="..."]`.

export type NexAgentSkinId = "prism" | "studio" | "amber" | "cobalt";

export interface NexAgentSkinMeta {
  id: NexAgentSkinId;
  label: string;
  swatches: readonly [string, string, string];
}

export const NEXAGENT_SKINS: readonly NexAgentSkinMeta[] = [
  { id: "prism", label: "棱镜黑曜", swatches: ["#0c0d12", "#7c6cff", "#34d399"] },
  { id: "studio", label: "翡翠工作室", swatches: ["#151817", "#267c50", "#cde8d8"] },
  { id: "amber", label: "暖金工坊", swatches: ["#110f0d", "#e09a3a", "#f1ebe0"] },
  { id: "cobalt", label: "深海钴蓝", swatches: ["#0b111c", "#4f86ff", "#38bdf8"] },
];

export const NEXAGENT_SKIN_STORAGE_KEY = "nexagent.skin";

export function isNexAgentSkin(value: unknown): value is NexAgentSkinId {
  return value === "prism" || value === "studio" || value === "amber" || value === "cobalt";
}

export function readNexAgentSkin(): NexAgentSkinId {
  try {
    const saved = localStorage.getItem(NEXAGENT_SKIN_STORAGE_KEY);
    if (isNexAgentSkin(saved)) return saved;
  } catch {
    // Storage unavailable.
  }
  return "prism";
}

export function writeNexAgentSkin(skin: NexAgentSkinId): void {
  try {
    localStorage.setItem(NEXAGENT_SKIN_STORAGE_KEY, skin);
  } catch {
    // Storage unavailable.
  }
}
