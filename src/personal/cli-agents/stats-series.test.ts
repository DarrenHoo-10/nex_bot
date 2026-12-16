import { describe, expect, it } from "vitest";
import type { CliStatsTrendPoint } from "../../../shared/cli-stats";
import { tokenStack, trendSegments, trendTicks } from "./stats-series";

function point(totalTokens: number, series?: Record<string, number>): CliStatsTrendPoint {
  return {
    bucket: "2026-12-01", totalTokens, series,
    inputTokens: totalTokens, outputTokens: 0, cacheReadTokens: 0,
    outputTps: { value: null, coverage: "unavailable" },
    cacheHitRate: { value: null, coverage: "unavailable" },
  };
}

describe("model trends", () => {
  it("keeps the largest contributors and preserves both overflow and unattributed usage", () => {
    const keys = Array.from({ length: 9 }, (_, i) => `model-${i + 1}`);
    const series = Object.fromEntries(keys.map((key, i) => [key, i + 1]));
    const stack = tokenStack([point(45, series), point(7, { "model-9": 4 })], keys);
    expect(stack.labels).toEqual([...keys.slice(2).reverse(), "其他"]);
    expect(stack.values[0].at(-1)).toBe(3);
    expect(stack.values[1].at(-1)).toBe(3);
    expect(stack.values.map((row) => row.reduce((sum, n) => sum + n, 0))).toEqual([45, 7]);
    expect(new Set(stack.colors).size).toBe(8);
  });

  it("labels an ungrouped response as total, not a specific model", () => {
    const result = tokenStack([point(12)], ["m1", "m2"], []);
    expect(result.labels).toEqual(["总量"]);
    expect(result.values).toEqual([[12]]);
  });

  it("keeps the same colour after filtering within a catalogue", () => {
    const keys = Array.from({ length: 8 }, (_, i) => `m${i}`);
    const before = tokenStack([point(8, Object.fromEntries(keys.map((key) => [key, 1])))], keys);
    const after = tokenStack([point(7, { extra: 2, m7: 5 })], ["extra", "m7"], before.palette);
    expect(after.colors[0]).toBe(before.colors[7]);
    expect(after.colors[1]).not.toBe(after.colors[0]);
  });

  it("leaves a gap at missing samples but keeps an actual zero", () => {
    expect(trendSegments([52, null, 55, 0, null])).toEqual([[0], [2, 3]]);
    expect(trendSegments([null, null])).toEqual([]);
  });

  it("keeps both ends and reduces ticks on a phone", () => {
    expect(trendTicks(1, 300)).toEqual([0]);
    expect(trendTicks(90, 300)).toEqual([0, 45, 89]);
    expect(trendTicks(90, 800).length).toBeGreaterThan(3);
  });
});
