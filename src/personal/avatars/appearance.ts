import { defaultAppearance, firstCreatedBotId, parseAppearance, type Appearance } from "../../../shared/personal-appearance.ts";
import type { RecordRow } from "../api";

export { CUSTOM_AVATAR_MAX_BYTES, customAvatarMime, customAvatarUrl, firstCreatedBotId, plushIds, type Appearance } from "../../../shared/personal-appearance.ts";

export function appearanceOf(bot?: RecordRow, firstId?: string): Appearance {
  try { if (bot?.appearance_json) return parseAppearance(JSON.parse(String(bot.appearance_json))); } catch { /* Older cached snapshot. */ }
  return defaultAppearance(String(bot?.id ?? ""), firstId);
}

export type CompanionState = "idle" | "thinking" | "working" | "approval" | "done" | "failed" | "offline" | "paused";
export const companionLabels: Record<CompanionState, string> = { idle: "准备好了", thinking: "正在思考", working: "正在执行", approval: "等你确认", done: "已完成", failed: "执行未完成", offline: "正在重新连接", paused: "已暂停" };
export function companionState(task?: RecordRow, approval = false, connected = true): CompanionState {
  if (!connected) return "offline";
  if (approval || task?.status === "awaiting_approval" || task?.status === "needs_reconciliation") return "approval";
  if (task?.status === "failed") return "failed";
  if (["paused", "cancelled", "rejected"].includes(String(task?.status))) return "paused";
  if (task?.status === "succeeded") return "done";
  if (task?.status === "queued" || task?.status === "running" && !task.active_tool) return "thinking";
  return task ? "working" : "idle";
}
