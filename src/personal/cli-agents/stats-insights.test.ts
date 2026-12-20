import { describe, expect, it } from "vitest";
import type { CliStatsBreakdownItem, CliStatsOverviewResponse, CliStatsSummary } from "../../../shared/cli-stats";
import { compactTokens, statsInsights } from "./stats-insights";

const metric = (value: number | null) => ({ value, p50: value }) as CliStatsBreakdownItem["outputTps"];
const model = (name: string, totalTokens: number, tps: number | null): CliStatsBreakdownItem => ({
  key: name, name, totalTokens, inputTokens: 0, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, reasoningTokens: 0,
  requestCount: 1, share: 0, cacheHitRate: metric(null), outputTps: metric(tps),
});
const summary = (patch: Partial<CliStatsSummary> = {}) => ({ currentStreakDays: 0, longestStreakDays: 0, activeDays: 0, ...patch }) as CliStatsSummary;
const overview = (patch: Partial<CliStatsOverviewResponse>): CliStatsOverviewResponse => ({ configured: true, period: "7d", calendar: [], summary: summary(), ...patch } as CliStatsOverviewResponse);

describe("statistics insights", () => {
  it("compares the last 7 days with the 7 before, filling days without usage", () => {
    const calendar = [
      { date: "2026-12-04", totalTokens: 1_000_000, activeTimeMs: 0, level: 1 },
      { date: "2026-12-10", totalTokens: 1_000_000, activeTimeMs: 0, level: 1 },
      { date: "2026-12-12", totalTokens: 1_500_000, activeTimeMs: 0, level: 2 },
      { date: "2026-12-17", totalTokens: 1_500_000, activeTimeMs: 0, level: 2 },
    ];
    const [trend] = statsInsights(overview({ calendar }), "2026-12-17");
    expect(trend).toMatchObject({ id: "trend", value: "+50%", sub: "比前 7 天 · 2.0M → 3.0M" });
    expect(trend!.chart).toEqual({ kind: "line", values: [1e6, 0, 0, 0, 0, 0, 1e6, 0, 1.5e6, 0, 0, 0, 0, 1.5e6] });
  });

  it("leaves out what the data cannot support", () => {
    expect(statsInsights(overview({ summary: undefined }), "2026-12-17")).toEqual([]);
    // No earlier week, a one-day streak, no peak hour, a single model.
    const lone = overview({ calendar: [{ date: "2026-12-17", totalTokens: 5, activeTimeMs: 0, level: 1 }], summary: summary({ currentStreakDays: 1 }), hourlyDistribution: { peakHour: null, buckets: [] }, models: [model("only", 5, 40)] });
    expect(statsInsights(lone, "2026-12-17")).toEqual([]);
  });

  it("names the streak, the busiest hour and the top and fastest models", () => {
    const data = overview({
      summary: summary({ currentStreakDays: 3, longestStreakDays: 5 }),
      calendar: [{ date: "2026-12-15", totalTokens: 1, activeTimeMs: 0, level: 1 }, { date: "2026-12-16", totalTokens: 1, activeTimeMs: 0, level: 1 }, { date: "2026-12-17", totalTokens: 1, activeTimeMs: 0, level: 1 }],
      hourlyDistribution: { peakHour: 23, buckets: [{ hour: 23, totalTokens: 300, outputTokens: 0, requestCount: 1, outputTps: metric(null) }, { hour: 9, totalTokens: 100, outputTokens: 0, requestCount: 1, outputTps: metric(null) }] },
      models: [model("small", 100, 120), model("big", 300, 60), model("none", 0, 200)],
    });
    const insights = statsInsights(data, "2026-12-17");
    expect(insights.map((item) => item.id)).toEqual(["streak", "hours", "model", "speed"]);
    expect(insights[0]).toMatchObject({ value: "3 天", sub: "最长 5 天 · 近 14 天用了 3 天" });
    expect(insights[1]).toMatchObject({ value: "23:00–00:00", sub: "占全天 75% 的 Tokens", chart: { kind: "bars", mark: 23 } });
    expect(insights[2]).toMatchObject({ value: "big", sub: "占 75% · 共 2 个模型", chart: { kind: "share", parts: [75, 25] } });
    expect(insights[3]).toMatchObject({ value: "small", sub: "120 tok/s · 平均 90 tok/s", chart: { kind: "bars", values: [120, 60], mark: 0 } });
  });

  it("writes token counts compactly", () => {
    expect([compactTokens(0), compactTokens(950), compactTokens(12_300), compactTokens(4_820_000), compactTokens(2.5e9)]).toEqual(["0", "950", "12.3K", "4.8M", "2.5B"]);
  });
});
