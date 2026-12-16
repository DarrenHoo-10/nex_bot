// Insight cards for the statistics overview (docs/plans/2026-12-16-tone-ui-redesign.md §11.9): a few
// sentences the numbers already support, each with a small chart. An insight without the data for it is
// left out rather than shown empty.
import type { CliStatsBreakdownItem, CliStatsOverviewResponse } from "../../../shared/cli-stats";

export type InsightChart =
  | { kind: "line"; values: number[] }
  | { kind: "bars"; values: number[]; mark: number }
  | { kind: "share"; parts: number[] }
  | { kind: "dots"; values: boolean[] };

export interface Insight { id: string; title: string; value: string; sub: string; chart: InsightChart }

export function compactTokens(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}K`;
  return String(Math.round(n));
}

const shift = (ymd: string, days: number) => {
  const date = new Date(`${ymd}T00:00:00Z`);
  date.setUTCDate(date.getUTCDate() + days);
  return date.toISOString().slice(0, 10);
};
const percent = (share: number) => (share <= 1 ? share * 100 : share);
const pad = (hour: number) => String(hour).padStart(2, "0");
const speedOf = (item: CliStatsBreakdownItem) => item.outputTps.p50 ?? item.outputTps.value ?? item.outputTps.mean ?? null;

/** The last `count` days up to `today`, oldest first, with days absent from the calendar as zero. */
function dailyTokens(data: CliStatsOverviewResponse, today: string, count: number): number[] {
  const byDate = new Map((data.calendar ?? []).map((day) => [day.date, day.totalTokens]));
  return Array.from({ length: count }, (_, index) => byDate.get(shift(today, index - count + 1)) ?? 0);
}

export function statsInsights(data: CliStatsOverviewResponse, today: string): Insight[] {
  const summary = data.summary, out: Insight[] = [];
  if (!summary) return out;
  const days = dailyTokens(data, today, 14);

  const previous = days.slice(0, 7).reduce((sum, value) => sum + value, 0);
  const recent = days.slice(7).reduce((sum, value) => sum + value, 0);
  if (previous > 0 && recent > 0) {
    const change = Math.round(((recent - previous) / previous) * 100);
    out.push({ id: "trend", title: "近 7 天 Tokens", value: Math.abs(change) < 1 ? "持平" : `${change > 0 ? "+" : "−"}${Math.abs(change)}%`, sub: `比前 7 天 · ${compactTokens(previous)} → ${compactTokens(recent)}`, chart: { kind: "line", values: days } });
  }

  if (summary.currentStreakDays >= 2) {
    out.push({ id: "streak", title: "连续使用", value: `${summary.currentStreakDays} 天`, sub: `最长 ${summary.longestStreakDays} 天 · 近 14 天用了 ${days.filter((value) => value > 0).length} 天`, chart: { kind: "dots", values: days.map((value) => value > 0) } });
  }

  const buckets = data.hourlyDistribution?.buckets ?? [], peak = data.hourlyDistribution?.peakHour;
  const hours = Array.from({ length: 24 }, (_, hour) => buckets.find((bucket) => bucket.hour === hour)?.totalTokens ?? 0);
  const allHours = hours.reduce((sum, value) => sum + value, 0);
  if (peak != null && peak >= 0 && peak < 24 && allHours > 0 && hours[peak]! > 0) {
    out.push({ id: "hours", title: "最忙的时段", value: `${pad(peak)}:00–${pad((peak + 1) % 24)}:00`, sub: `占全天 ${Math.round((hours[peak]! / allHours) * 100)}% 的 Tokens`, chart: { kind: "bars", values: hours, mark: peak } });
  }

  const models = [...(data.models ?? [])].filter((item) => item.totalTokens > 0).sort((a, b) => b.totalTokens - a.totalTokens);
  if (models.length >= 2) {
    const top = models[0]!, total = models.reduce((sum, item) => sum + item.totalTokens, 0);
    const shares = models.map((item) => (total > 0 ? (item.totalTokens / total) * 100 : percent(item.share)));
    const parts = shares.length > 4 ? [...shares.slice(0, 3), shares.slice(3).reduce((sum, value) => sum + value, 0)] : shares;
    out.push({ id: "model", title: "用得最多的模型", value: top.name, sub: `占 ${Math.round(shares[0]!)}% · 共 ${models.length} 个模型`, chart: { kind: "share", parts } });
  }

  const timed = models.map((item) => ({ item, speed: speedOf(item) })).filter((entry): entry is { item: CliStatsBreakdownItem; speed: number } => entry.speed != null && entry.speed > 0).sort((a, b) => b.speed - a.speed);
  if (timed.length >= 2) {
    const fastest = timed[0]!, mean = timed.reduce((sum, entry) => sum + entry.speed, 0) / timed.length;
    out.push({ id: "speed", title: "输出最快的模型", value: fastest.item.name, sub: `${Math.round(fastest.speed)} tok/s · 平均 ${Math.round(mean)} tok/s`, chart: { kind: "bars", values: timed.map((entry) => entry.speed), mark: 0 } });
  }
  return out;
}
