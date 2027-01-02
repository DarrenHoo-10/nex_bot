import { useEffect, useMemo, useState } from "react";
import type { CliStatsOverviewResponse } from "../../../shared/cli-stats";
import { formatCompactTokens } from "../../../shared/token-count";
import { buildQuotaAccounts, type QuotaAccountSummary } from "./composer-telemetry";
import type { FloatPreferences } from "./float-bridge";
import { quotaAlias } from "./quota-display";
import { useStatsCache, useStatsRequest } from "./stats-cache";
import { useStatsToday } from "./TokenActivityCalendar";

export function floatTokens(data: CliStatsOverviewResponse | null, settings: FloatPreferences) {
  const n = data?.summary?.totalTokens;
  if (!data?.configured || data.error || n == null || !Number.isFinite(n) || n < 0) return "—";
  // Core echoes deviceId even if it could not resolve the collector and returned an unfiltered sum.
  if (settings.scope === "local" && (!settings.deviceId || settings.deviceId !== data.deviceId
    || !data.installationId || data.installationId === "all")) return "—";
  // Keep the smaller unit until the actual threshold, without rounding to 1000K or 1000M.
  const factor = n < 1_000_000 ? 1_000 : 1_000_000;
  if (n < 1_000_000_000 && Math.round(n / factor) === 1_000) {
    return Math.floor(n / (factor / 10)) / 10 + (factor === 1_000 ? "K" : "M");
  }
  return formatCompactTokens(n);
}

export function floatAccount(accounts: QuotaAccountSummary[], settings: FloatPreferences) {
  if (settings.account) return accounts.find(item => item.id === settings.account);
  const candidates = accounts.filter(item => settings.period === "week" ? item.weekly : item.fiveHour);
  const local = candidates.filter(item => item.onDevice);
  return local.length === 1 ? local[0] : candidates.length === 1 ? candidates[0] : undefined;
}

export function accountTitle(item: QuotaAccountSummary) {
  const name = item.accountId ? quotaAlias(item.accountId) || item.accountId.slice(0, 8).toUpperCase() : item.sources;
  return name ? item.label + " · " + name : item.label;
}

export function remainingLabel(value?: number) {
  if (value === undefined) return "—";
  return value > 0 && value < 1 ? "<1%" : Math.round(value) + "%";
}

export function useFloatUsage(settings: FloatPreferences | undefined, visible: boolean, settingsOnly = false) {
  const enabled = !!settings?.usage && visible;
  const deviceId = settings?.deviceId;
  const local = settings?.scope === "local";
  const cache = useStatsCache();
  const day = useStatsToday();
  const query = useMemo(() => ({
    range: "today" as const, tzOffsetMinutes: -new Date().getTimezoneOffset(), deviceId: local ? deviceId : undefined,
  }), [local, deviceId, day]);
  const today = useStatsRequest(cache.overview, enabled && !settingsOnly && (!local || !!deviceId), day, query);
  const quotas = useStatsRequest(cache.quotas, enabled, day);
  const [, tick] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    const timer = window.setInterval(() => tick(v => v + 1), 30_000);
    return () => window.clearInterval(timer);
  }, [enabled]);
  const accounts = enabled ? buildQuotaAccounts(quotas.data, deviceId, Date.now(), !!quotas.error || !!quotas.data?.error) : [];
  const account = settings && floatAccount(accounts, settings);
  const selected = account?.live ? account : undefined;
  const weekly = selected?.weekly;
  const fiveHour = selected?.fiveHour;
  const ring = settings?.period === "week" ? weekly : fiveHour;
  const title = account ? accountTitle(account) : accounts.length || settings?.account ? "请选择额度账号" : "暂无额度数据";
  return {
    accounts, account, weekly, fiveHour, title, ring: ring?.remainingPercent,
    tokens: enabled && settings && !today.error ? floatTokens(today.data, settings) : "—",
  };
}
