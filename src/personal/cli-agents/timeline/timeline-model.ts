import { DAY_MS, HOUR_MS as H, dayStart, shanghaiDate, type HourRow, type SessionSummary, type TimelineSegment } from "../../../../shared/cli-timeline";

// Hours level: 132px an hour; idle of two hours or more folds into a 44px break.
export const HOUR_PX = 132, BREAK_W = 44;
const BREAK_MIN = 2 * H, MIN = 60_000, PAD = 15 * MIN;
// Expanded cards, kept in step with timeline.css: the body starts 12px below the 6px strip,
// head 18px, each list line 18px, and an item wraps to at most two lines.
export const CARD_MIN = 184, CARD_GAP = 10, LIST_MIN = 120, TITLE_MIN = 40, LINE = 18;
export const MAX_DAYS = 7;

interface Interval { s: number; e: number }
export interface Part extends Interval { gap: boolean; x: number; width: number }
const floorHour = (t: number) => Math.floor(t / H) * H;
const ceilHour = (t: number) => Math.ceil(t / H) * H;
const pad2 = (n: number) => String(n).padStart(2, "0");

/** Clock time in China, where Core keeps its days. */
export const hm = (ts: number) => new Date(ts + 8 * H).toISOString().slice(11, 16);
export function md(date: string) { return `${Number(date.slice(5, 7))}月${Number(date.slice(8, 10))}日`; }
export function addDays(date: string, n: number) { return shanghaiDate(dayStart(date) + n * DAY_MS); }
export function relativeDay(date: string, today: string) {
  return date === today ? "今天" : date === addDays(today, -1) ? "昨天" : md(date);
}
export const WEEKDAY = "日一二三四五六";
export const weekday = (date: string) => WEEKDAY[new Date(dayStart(date) + 8 * H).getUTCDay()];
export function duration(ms: number) {
  const minutes = Math.max(1, Math.round(ms / MIN));
  if (minutes < 60) return `${minutes} 分钟`;
  const h = Math.floor(minutes / 60), m = minutes % 60;
  return m ? `${h} 小时 ${m} 分` : `${h} 小时`;
}

/** The chart starts at the first activity. Two hours or more with no activity in any row fold into a
 *  narrow break; visible stretches run on whole hours, padded by a quarter hour. A live range ends one
 *  hour after `live` so "now" sits clear of the edge. */
export function buildScale(activity: Interval[], from: number, to: number, live?: number) {
  const points = activity.filter(p => p.e > from && p.s < to).map(p => ({ s: Math.max(from, p.s), e: Math.min(to, p.e) }));
  if (live !== undefined) points.push({ s: live, e: live });
  if (!points.length) points.push({ s: from, e: to });
  points.sort((a, b) => a.s - b.s);
  const clusters: Interval[] = [];
  for (const p of points) {
    const last = clusters.at(-1);
    if (last && p.s - last.e < BREAK_MIN) last.e = Math.max(last.e, p.e);
    else clusters.push({ ...p });
  }
  const stretches: Interval[] = [];
  clusters.forEach((c, i) => {
    const s = Math.max(floorHour(from), floorHour(c.s - PAD));
    const e = i === clusters.length - 1 && live !== undefined ? ceilHour(live + H) : Math.min(ceilHour(to), ceilHour(c.e + PAD));
    const last = stretches.at(-1);
    if (last && s - last.e < H) last.e = Math.max(last.e, e);
    else stretches.push({ s, e: Math.max(e, s + H) });
  });
  const parts: Part[] = [];
  let width = 0;
  stretches.forEach((p, i) => {
    if (i) { parts.push({ gap: true, s: stretches[i - 1].e, e: p.s, x: width, width: BREAK_W }); width += BREAK_W; }
    const w = (p.e - p.s) / H * HOUR_PX;
    parts.push({ gap: false, s: p.s, e: p.e, x: width, width: w });
    width += w;
  });
  const x = (ts: number) => {
    if (ts <= parts[0].s) return 0;
    for (const p of parts) if (ts <= p.e) return p.x + (ts - p.s) / Math.max(1, p.e - p.s) * p.width;
    return width;
  };
  /** The moment at a pixel, so a refresh or a return can keep the same time in view. */
  const time = (px: number) => {
    if (px <= 0) return parts[0].s;
    for (const p of parts) if (px <= p.x + p.width) return p.s + (px - p.x) / Math.max(1, p.width) * (p.e - p.s);
    return parts[parts.length - 1].e;
  };
  return { parts, width: Math.round(width), x, time, start: parts[0].s, end: parts[parts.length - 1].e };
}
export type TimelineScale = ReturnType<typeof buildScale>;

/** Hour labels inside visible stretches. Midnight and the first hour after a break that crosses
 *  into a new day carry the date. */
export function scaleTicks(scale: TimelineScale) {
  const ticks: { ts: number; label: string; major: boolean }[] = [];
  const last = scale.parts.length - 1;
  scale.parts.forEach((p, i) => {
    if (p.gap) return;
    let first = true;
    for (let t = ceilHour(p.s); t <= p.e; t += H) {
      if ((t === p.s && i > 0) || (t === p.e && i < last)) continue;
      const date = shanghaiDate(t), hour = Number(hm(t).slice(0, 2));
      const newDay = first && i > 0 && shanghaiDate(scale.parts[i - 1].s) !== date;
      ticks.push({ ts: t, label: hour === 0 ? md(date) : newDay ? `${md(date)} ${pad2(hour)}:00` : `${pad2(hour)}:00`, major: hour === 0 || newDay });
      first = false;
    }
  });
  return ticks;
}
export function breakLabel(p: Interval) {
  const hours = Math.round((p.e - p.s) / H);
  return hours >= 1 ? `${hours} 小时` : `${Math.round((p.e - p.s) / MIN)} 分`;
}

/** A turn is live while its session still runs it; a wait is the session waiting for you. */
export function tone(row: Pick<HourRow, "state" | "online">, t: TimelineSegment): "live" | "wait" | "waited" | "done" {
  if (t.kind === "wait") return t.outcome === "open" && row.state === "waiting" ? "wait" : "waited";
  return t.outcome === "open" && row.state === "running" && row.online ? "live" : "done";
}

const STOP = new Set(["继续", "好的", "好", "可以", "嗯", "行", "ok", "okay", "yes", "go", "continue"]);
/** The first sentence, on one line. */
export function sentence(text?: string) {
  const first = (text ?? "").trim().split(/\r?\n/, 1)[0] ?? "";
  return (first.match(/^[^。！？!?]*[。！？!?]?/)?.[0] ?? "").split(/\.\s/, 1)[0].trim();
}
/** The first clause of a sentence, for when the sentence does not fit. */
function clause(text: string) {
  const head = text.split(/[，,；;：:]/, 1)[0].trim();
  return head && head !== text ? head : "";
}
const meaningful = (text: string) => text.length >= 4 && !STOP.has(text.replace(/[。！？!?.]+$/, "").toLowerCase());
const unique = (list: (string | undefined | null | false)[]) => [...new Set(list.filter((v): v is string => !!v && !!v.trim()))];

/** What a bar may say, longest first: plan steps, then the request, then the reply. Never a model. */
export function barCandidates(row: Pick<HourRow, "waitingFor" | "state">, t: TimelineSegment) {
  if (t.kind === "wait") {
    const ask = sentence(t.prompt) || (t.outcome === "open" ? sentence(row.waitingFor) : "");
    return unique([ask, clause(ask), "等你处理", "等你"]);
  }
  const done = t.plan?.done ?? [], doing = t.plan?.doing, out: string[] = [];
  if (doing) {
    const short = clause(doing);
    if (done.length) out.push(`${done.join("、")}；进行中：${doing}`);
    out.push(`进行中：${doing}`, ...(short ? [`进行中：${short}`] : []), doing, short);
  }
  if (done.length) { out.push(done.join("、")); if (done.length > 1) out.push(`${done[0]} 等 ${done.length} 项`); out.push(done[0]); }
  const ask = sentence(t.prompt), reply = sentence(t.reply);
  if (meaningful(ask)) out.push(ask, clause(ask));
  out.push(reply, clause(reply));
  return unique(out);
}
/** An expanded card is titled by the request and lists what the turn did. */
export function cardContent(row: Pick<HourRow, "waitingFor" | "state">, t: TimelineSegment) {
  if (t.kind === "wait") {
    const ask = (t.prompt || (t.outcome === "open" ? row.waitingFor : "") || "").trim();
    return { titles: ["等你处理", "等你"], items: ask ? [ask] : [], now: "" };
  }
  const ask = sentence(t.prompt);
  const titles = unique([meaningful(ask) ? ask : "", meaningful(ask) ? clause(ask) : "", ...barCandidates(row, t)]);
  const items = unique([...(t.plan?.done ?? []), ...(t.events ?? []).map(e => e.label)]);
  if (!items.length) { const reply = sentence(t.reply); if (reply && reply !== titles[0]) items.push(reply); }
  return { titles, items, now: t.outcome === "open" ? t.plan?.doing ?? "" : "" };
}
/** Text width in px for a role: bar text, card title, card time (monospace) or a list line. */
export type Measure = (text: string, kind?: "bar" | "title" | "time" | "list") => number;
const replyLine = (t: TimelineSegment) => t.kind === "run" ? sentence(t.reply) : "";
export function fitText(candidates: string[], width: number, measure: Measure, kind: "bar" | "title" = "bar") {
  return candidates.find(c => measure(c, kind) <= width) ?? "";
}

export interface CardLayout {
  t: TimelineSegment; x: number; w: number; bar: number; mode: "full" | "title" | "strip";
  title: string; time: string; showTime: boolean; items: string[]; now: string; height: number;
}
/** One line per session: a card never reaches past the next turn, a folded break or the chart edge,
 *  and a narrow card drops its list, then its title. */
export function layoutCards(row: Pick<HourRow, "waitingFor" | "state" | "online">, turns: TimelineSegment[], scale: TimelineScale,
  measure: Measure, time: (t: TimelineSegment) => string) {
  const xs = turns.map(t => scale.x(t.s));
  return turns.map((t, i): CardLayout => {
    const x = xs[i], bar = Math.max(4, scale.x(t.e) - x);
    const fold = scale.parts.find(p => p.gap && p.x >= x);
    const limit = Math.min(i + 1 < turns.length ? xs[i + 1] - CARD_GAP : scale.width, fold ? fold.x - 6 : scale.width) - x;
    const w = Math.max(4, Math.min(Math.max(bar, CARD_MIN), limit));
    const content = cardContent(row, t), label = time(t);
    let title = fitText(content.titles, w - 22 - measure(label, "time") - 8, measure, "title"), showTime = true;
    if (!title) { title = fitText(content.titles, w - 22, measure, "title"); showTime = false; }
    // A card too narrow for a list shows its title, and one too narrow for any title only its strip.
    const mode = w >= LIST_MIN ? "full" : w >= TITLE_MIN && title ? "title" : "strip";
    // A list line that repeats the title says nothing new; the reply then fills an empty list.
    let items = content.items.filter(v => v !== title);
    if (!items.length && replyLine(t) && replyLine(t) !== title) items = [replyLine(t)];
    const shown = items.length > 4 ? [...items.slice(0, 3), `还有 ${items.length - 3} 项`] : items;
    const now = tone(row, t) === "live" ? content.now : "";
    const lines = mode === "full" ? [...shown, ...(now ? ["正在：" + now] : [])]
      .reduce((n, text) => n + Math.min(2, Math.max(1, Math.ceil(measure(text, "list") / Math.max(40, w - 34)))), 0) : 0;
    return { t, x, w, bar, mode, title, time: label, showTime, items: mode === "full" ? shown : [], now: mode === "full" ? now : "",
      height: mode === "strip" ? 6 : 52 + lines * LINE };
  });
}

/** Waiting sessions first, then running ones, each by latest activity. */
export function sortRows<T extends { state: string; turns?: TimelineSegment[] }>(rows: T[]) {
  const rank = (r: T) => r.state === "waiting" ? 0 : r.state === "running" ? 1 : 2;
  const latest = (r: T) => Math.max(0, ...(r.turns ?? []).map(t => t.e));
  return [...rows].sort((a, b) => rank(a) - rank(b) || latest(b) - latest(a));
}
export function summaryTip(title: string, summary?: SessionSummary) {
  if (!summary) return title;
  return [title, summary.goal, ...summary.done.map(d => "• " + d), "当前：" + summary.now, ...(summary.next ? ["下一步：" + summary.next] : [])].join("\n");
}
export function toggleAll(keys: string[], expanded: Set<string>) {
  return keys.length && keys.every(k => expanded.has(k)) ? new Set<string>() : new Set(keys);
}

/** The range picked in the header: the last 24 hours (live), one day (hours level) or 2 to 7 days. */
export type TimelineRange = { kind: "last24" } | { kind: "days"; start: string; end: string };
export function rangeWindow(range: TimelineRange, now: number) {
  const today = shanghaiDate(now);
  if (range.kind === "last24") return { from: now - DAY_MS, to: now, live: true, hours: true, label: "最近 24 小时", days: [] as string[] };
  const from = dayStart(range.start), to = Math.min(dayStart(range.end) + DAY_MS, now);
  const days: string[] = [];
  for (let d = range.start; d <= range.end; d = addDays(d, 1)) days.push(d);
  const single = range.start === range.end;
  return { from, to, live: single && range.start === today, hours: single,
    label: single ? relativeDay(range.start, today) : `${md(range.start)} – ${md(range.end)}`, days };
}
/** Six calendar weeks around `month` (yyyy-mm-01), Monday first. */
export function monthGrid(month: string) {
  const first = dayStart(month), lead = (new Date(first + 8 * H).getUTCDay() + 6) % 7;
  return Array.from({ length: 42 }, (_, i) => shanghaiDate(first + (i - lead) * DAY_MS));
}
export function shiftMonth(month: string, n: number) {
  const y = Number(month.slice(0, 4)), m = Number(month.slice(5, 7)) - 1 + n;
  return `${y + Math.floor(m / 12)}-${pad2(((m % 12) + 12) % 12 + 1)}-01`;
}
export const daysBetween = (a: string, b: string) => Math.round((dayStart(b) - dayStart(a)) / DAY_MS);
