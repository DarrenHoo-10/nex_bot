// Shared by the dashboard and the composer. Account notes never leave this device.
export const quotaAliasKey = (id: string) => `nexagent.quotaAlias.${id}`;

export function quotaAlias(id: string): string {
  try { return localStorage.getItem(quotaAliasKey(id))?.trim() ?? ""; } catch { return ""; }
}

export function formatQuotaTime(ts?: number | null): string {
  if (ts === undefined || ts === null || !Number.isFinite(ts) || ts <= 0) return "";
  const ms = ts > 1e12 ? ts : ts * 1000;
  const date = new Date(ms);
  const now = new Date();
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  if (sameDay) return `${hh}:${mm}`;
  return `${date.getMonth() + 1}/${date.getDate()} ${hh}:${mm}`;
}

export const QUOTA_STATUS_LABELS: Record<string, string> = {
  ready: "正常", ok: "正常", stale: "历史读数", expired: "快照已过期",
  unavailable: "未读取到配额", network_error: "读取失败", auth_required: "需要登录", no_quota: "无配额", unlimited: "不限额度",
};
