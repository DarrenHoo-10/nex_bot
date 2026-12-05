import { HOUR_MS as H, shanghaiDate, type TimelineSegment } from "../../../../shared/cli-timeline";

interface Interval { s: number; e: number }
interface Part extends Interval { gap: boolean; x: number; width: number }
const floor = (n: number) => Math.floor(n/H)*H;
const ceil = (n: number) => Math.ceil(n/H)*H;

export function buildScale(activity: Interval[], from: number, to: number, now?: number) {
  const points = activity.filter(p => p.s < to && p.e > from).map(p => ({ s: Math.max(from,p.s), e: Math.min(to,p.e) }));
  if (now !== undefined && now >= from && now <= to) points.push({ s: now, e: now });
  if (!points.length) points.push({ s: from, e: to });
  const clusters: Interval[] = [];
  for (const point of points.sort((a,b) => a.s-b.s)) {
    const last = clusters.at(-1);
    if (last && point.s-last.e < 2*H) last.e = Math.max(last.e,point.e);
    else clusters.push({ ...point });
  }
  const stretches: Interval[] = [];
  for (const c of clusters) {
    const s = Math.max(from,floor(c.s)), e = Math.min(to,ceil(c.e || c.s));
    const last = stretches.at(-1);
    if (last && s-last.e < H) last.e = Math.max(last.e,e);
    else stretches.push({ s, e });
  }
  const parts: Part[] = [];
  let width = 0;
  function append(s: number, e: number, gap: boolean) {
    const w = gap ? 44 : Math.max(1,(e-s)*132/H);
    parts.push({ s, e, x: width, width: w, gap });
    width += w;
  }
  for (const span of stretches) {
    const last = parts.at(-1);
    if (last) append(last.e,span.s,true);
    append(span.s,span.e,false);
  }
  function x(ts: number) {
    const p = parts.find(p => ts <= p.e);
    return p ? p.x + Math.max(0,ts-p.s)/Math.max(1,p.e-p.s)*p.width : width;
  }
  return { parts, width, x };
}
export type TimelineScale = ReturnType<typeof buildScale>;
export function scaleTicks(scale: TimelineScale) {
  const ticks: { ts: number; label: string }[] = [];
  for (const [i,p] of scale.parts.entries()) {
    if (p.gap) continue;
    const firstTick = i > 0 && ceil(p.s) === p.s ? p.s + H : ceil(p.s);
    for (let t = firstTick; t <= p.e; t += H) {
      if (t === p.e && i+1 < scale.parts.length) continue;
      const hour = new Date(t+8*H).getUTCHours(), date = shanghaiDate(t);
      const prefix = t === firstTick && i > 0 && date !== shanghaiDate(scale.parts[i-1].s);
      const time = String(hour).padStart(2,"0")+":00";
      ticks.push({ ts:t, label: hour === 0 ? date.slice(5) : prefix ? date.slice(5)+" "+time : time });
    }
  }
  return ticks;
}
export function candidates(t: TimelineSegment) {
  const done = t.plan?.done ?? [];
  const sentence = (s?: string) => s?.trim().match(/^[^\r\n。！？!?]*[。！？!?]?/)?.[0].split(/\.\s/,1)[0] ?? "";
  return [...new Set([done.join("、"),done.length > 1 ? done[0]+" 等 "+done.length+" 项" : "",...done,
    sentence(t.prompt),sentence(t.reply)].filter(Boolean))];
}
export function fitText(options: string[], width: number, measure: (s: string) => number) {
  return options.find(label => measure(label) <= width) ?? "";
}
export function cardContent(options: string[], width: number, expanded: boolean, measure: (s: string) => number) {
  return { title: fitText(options,width-12,measure), showList: expanded && width >= 94 };
}
export function cardWidth(scale: TimelineScale, start: number, next?: number) {
  const gap = scale.parts.find(p => p.gap && p.s >= start);
  return Math.max(0, Math.min(scale.width, gap?.x ?? Infinity, next === undefined ? Infinity : scale.x(next)) - scale.x(start)-2);
}
export function toggleAll(keys: string[], expanded: Set<string>) {
  return keys.every(k => expanded.has(k)) ? new Set<string>() : new Set(keys);
}
