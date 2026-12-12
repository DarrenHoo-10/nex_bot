import type { CliStatsTrendPoint } from "../../../shared/cli-stats";

const slots = 8;

// Keep surviving series in their existing colour slots, even if the order or
// number of categories changes. Reclaim a hidden slot only when all are full.
function nextPalette(visible: string[], previous: readonly string[]) {
  const palette = previous.slice();
  for (const name of [...visible].sort()) {
    if (palette.includes(name)) continue;
    if (palette.length < slots) palette.push(name);
    else palette[palette.findIndex((key) => !visible.includes(key))] = name;
  }
  return palette;
}

export function tokenStack(points: readonly CliStatsTrendPoint[], seriesKeys: readonly string[], previous: readonly string[] = []) {
  const totals = new Map<string, number>(seriesKeys.map((key) => [key, 0]));
  let grouped = false;
  let incomplete = false;
  for (const point of points) {
    let sum = 0;
    for (const [key, value] of Object.entries(point.series ?? {})) {
      totals.set(key, (totals.get(key) ?? 0) + value);
      sum += value;
    }
    if (sum > 0) grouped = true;
    if (sum < point.totalTokens) incomplete = true;
  }
  if (!grouped) return { palette: previous, labels: ["总量"], colors: ["var(--na-accent)"], values: points.map((p) => [p.totalTokens]) };

  const other = incomplete || totals.size > slots;
  // Keep the largest contributors visible even when the server lists names alphabetically.
  const ranked = [...totals.keys()].sort((a, b) => totals.get(b)! - totals.get(a)!);
  const visible = ranked.slice(0, other ? slots - 1 : slots);
  const palette = nextPalette(visible, previous);
  const colors = visible.map((key) => `var(--na-series-${palette.indexOf(key) + 1})`);
  if (other) colors.push("var(--na-series-other)");
  const values = points.map((point) => {
    const row = visible.map((key) => point.series?.[key] ?? 0);
    if (other) row.push(Math.max(0, point.totalTokens - row.reduce((a, b) => a + b, 0)));
    return row;
  });
  return { palette, labels: other ? [...visible, "其他"] : visible, colors, values };
}

// Preserve the original bucket indices. Filtering out empty points before
// drawing would imply an observation across the gap and misdirect hit testing.
export function trendSegments(values: readonly (number | null)[]) {
  const segments: number[][] = [];
  let current: number[] = [];
  values.forEach((v, i) => {
    if (v == null || !Number.isFinite(v)) {
      current = [];
    } else {
      if (!current.length) segments.push(current);
      current.push(i);
    }
  });
  return segments;
}

export function trendTicks(count: number, width: number) {
  if (count <= 1) return count ? [0] : [];
  const n = Math.min(count, Math.max(2, Math.floor(width / 82)));
  return Array.from({ length: n }, (_, i) => Math.round((i * (count - 1)) / (n - 1)));
}
