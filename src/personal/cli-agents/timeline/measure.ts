import type { Measure } from "./timeline-model";

// Text is measured with the font the chart draws it in, so a label is only chosen when it fits.
const FONTS = { bar: "500 12px", title: "600 12.5px", list: "400 12px" } as const;
const MONO = '500 10.5px ui-monospace, "SF Mono", "Cascadia Mono", Consolas, monospace';
let context: CanvasRenderingContext2D | null | undefined;
let family = "system-ui, sans-serif";
const cache = new Map<string, number>();

export function setMeasureFamily(next: string) {
  if (next && next !== family) { family = next; cache.clear(); }
}

export const measure: Measure = (text, kind = "bar") => {
  const key = kind + "\u0000" + text;
  const hit = cache.get(key);
  if (hit !== undefined) return hit;
  if (context === undefined) {
    try { context = typeof document === "undefined" ? null : document.createElement("canvas").getContext("2d"); }
    catch { context = null; }
  }
  let width: number;
  if (context) {
    context.font = kind === "time" ? MONO : `${FONTS[kind]} ${family}`;
    width = context.measureText(text).width;
  } else {
    const size = kind === "time" ? 6.4 : kind === "title" ? 13 : 12;
    width = [...text].reduce((n, ch) => n + (/[⺀-￿]/.test(ch) ? size : size * 0.58), 0);
  }
  if (cache.size > 4000) cache.clear();
  cache.set(key, width);
  return width;
};
