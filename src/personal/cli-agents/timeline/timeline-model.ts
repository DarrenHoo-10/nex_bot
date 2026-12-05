import type { CliSessionKey } from "../../../../shared/cli-agents";
import { DAY_MS, HOUR_MS as H, dayStart, shanghaiDate, type HourRow, type SessionSummary, type TimelineSegment } from "../../../../shared/cli-timeline";
import { ROUTINE_REQUESTS, TEAM_LINE, replyText, requestText } from "../../../../shared/cli-turn-text";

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

const STOP = new Set(["继续", "好的", "好", "可以", "嗯", "行", "对", "是的", "ok", "okay", "yes", "go", "continue"]);
/** The first sentence, on one line. */
export function sentence(text?: string) {
  const first = (text ?? "").trim().split(/\r?\n/, 1)[0] ?? "";
  return (first.match(/^[^。！？!?]*[。！？!?]?/)?.[0] ?? "").split(/\.\s/, 1)[0].trim();
}
const plainWords = (text: string) => text.replace(/[。！？!?.~～]+$/, "").toLowerCase();
/** Words that say something: more than a one-word nudge such as "ok" or "继续". */
const says = (text: string) => [...text].length >= 4 && !STOP.has(plainWords(text));
/** The first clause of a sentence, for when the sentence does not fit; "" when that clause says nothing alone. */
function clause(text: string) {
  const head = text.split(/[，,；;：:]/, 1)[0].trim();
  return head && head !== text && says(head) ? head : "";
}
const unique = (list: (string | undefined | null | false)[]) => [...new Set(list.filter((v): v is string => !!v && !!v.trim()))];
const clip = (text: string, count: number) => [...text].length > count ? [...text].slice(0, count).join("") + "…" : text;

/** Turns less than a quarter hour apart read as one stretch of work: one bar collapsed, one card expanded. */
export const BLOCK_GAP = 15 * MIN;
export interface Block { id: string; s: number; e: number; turns: TimelineSegment[] }
export function blocks(turns: TimelineSegment[], gap = BLOCK_GAP): Block[] {
  const out: Block[] = [];
  for (const t of turns) {
    const last = out.at(-1);
    if (last && t.s - last.e <= gap) { last.turns.push(t); last.e = Math.max(last.e, t.e); }
    else out.push({ id: t.id, s: t.s, e: t.e, turns: [t] });
  }
  return out;
}
type RowFacts = Pick<HourRow, "waitingFor" | "state" | "online" | "title">;
/** Live while the session runs it. A block of waits only is waiting (or was); any other block is done,
 *  with its waits striped inside. */
export function blockTone(row: Pick<HourRow, "state" | "online">, b: Block) {
  const tones = b.turns.map(t => tone(row, t));
  if (tones.includes("live")) return "live";
  return b.turns.every(t => t.kind === "wait") ? tones[tones.length - 1] : "done";
}
/** The wait a block ends in while the session waits for you, as its question. */
function openWait(row: RowFacts, b: Block) {
  const last = b.turns[b.turns.length - 1];
  return last.kind === "wait" && tone(row, last) === "wait" ? sentence(last.prompt) || sentence(row.waitingFor) || "处理请求" : "";
}

/** One turn's request. A team line that repeats the row's title keeps only who sent it and what kind. */
function said(row: RowFacts, t: TimelineSegment) {
  const text = sentence(requestText(t.prompt ?? ""));
  const tail = " · " + row.title;
  const own = row.title && text.endsWith(tail) && text.length > tail.length ? text.slice(0, -tail.length) : text;
  // 0: the user's words, 1: a team message, 2: a nudge or routine line.
  const rank = ROUTINE_REQUESTS.has(own) ? 2 : TEAM_LINE.test(own) ? 1 : says(own) ? 0 : 2;
  return { t, text: own, rank };
}
const requests = (row: RowFacts, turns: TimelineSegment[]) => turns.filter(t => t.kind === "run").map(t => said(row, t)).filter(r => r.text);
/** The last reply of a block worth a line. */
function lastReply(b: Block) {
  for (let i = b.turns.length - 1; i >= 0; i--) {
    const t = b.turns[i], text = t.kind === "run" ? sentence(replyText(t.reply ?? "")) : "";
    if (text) return text;
  }
  return "";
}

/** What a wait says: its question, else that it waits. */
export function waitCandidates(row: Pick<HourRow, "waitingFor">, t: TimelineSegment) {
  const ask = sentence(t.prompt) || (t.outcome === "open" ? sentence(row.waitingFor) : "");
  return unique([ask, clause(ask), "等你处理", "等你"]);
}
/** What a bar may say, as groups in order of preference, each longest first: the plan, the user's request,
 *  a team message, the last reply, the commits, a routine line. Never a model. fitText() keeps to the first
 *  group, so a reply never stands in for a request only because it is shorter. */
export function barCandidates(row: RowFacts, b: Block): string[][] {
  const runs = b.turns.filter(t => t.kind === "run");
  if (!runs.length) return [waitCandidates(row, b.turns[b.turns.length - 1])];
  const groups: (string | undefined)[][] = [];
  const doing = runs.find(t => tone(row, t) === "live")?.plan?.doing, done = unique(runs.flatMap(t => t.plan?.done ?? []));
  if (doing) groups.push([done.length ? `${done.join("、")}；进行中：${doing}` : "", `进行中：${doing}`, clause(doing) && `进行中：${clause(doing)}`, doing, clause(doing)]);
  else if (done.length) groups.push([done.join("、"), done.length > 1 ? `${done[0]} 等 ${done.length} 项` : "", done[0]]);
  const asked = requests(row, runs);
  for (const rank of [0, 1]) { const text = asked.find(r => r.rank === rank)?.text; if (text) groups.push([text, clause(text)]); }
  const reply = lastReply(b);
  groups.push([reply, clause(reply)]);
  const events = unique(runs.flatMap(t => (t.events ?? []).map(e => e.label)));
  groups.push([events.join(" · "), events[0]], asked.filter(r => r.rank === 2).map(r => r.text));
  return groups.map(g => unique(g)).filter(g => g.length);
}
/** An expanded card is titled by the block's first request and lists, in order, what came after it:
 *  later requests, finished plan steps and commits. */
export function cardContent(row: RowFacts, b: Block) {
  const runs = b.turns.filter(t => t.kind === "run"), wait = openWait(row, b);
  if (!runs.length) {
    const ask = sentence(b.turns[b.turns.length - 1].prompt);
    return { titles: [wait ? ["等你处理", "等你"] : ["已处理"]], items: wait || !ask ? [] : [ask], now: "", wait };
  }
  const asked = requests(row, runs), lead = asked.find(r => r.rank === 0) ?? asked.find(r => r.rank === 1);
  const titles = [...(lead ? [unique([lead.text, clause(lead.text)])] : []), ...barCandidates(row, b)];
  // A request sent again (same opening words) is the same request.
  const opening = (text: string) => { const head = clause(text); return [...head].length >= 6 ? head : text; };
  const seen = new Set(lead ? [opening(lead.text)] : []), items: string[] = [];
  for (const t of runs) {
    const own = asked.find(r => r.t === t);
    if (own && own.rank < 2 && !seen.has(opening(own.text))) { seen.add(opening(own.text)); items.push(own.text); }
    items.push(...(t.plan?.done ?? []), ...(t.events ?? []).map(e => e.label));
  }
  const now = runs.find(t => tone(row, t) === "live")?.plan?.doing ?? "";
  return { titles, items: unique(items), now, wait };
}
/** The hover text of a bar or card: when, how long, then each turn on a line. */
export function describeBlock(row: RowFacts & Pick<HourRow, "hasLedger">, b: Block, time: string) {
  const runs = b.turns.filter(t => t.kind === "run").length;
  const lines = [`${time} · ${duration(b.e - b.s)}${runs > 1 ? ` · ${runs} 轮` : ""}`];
  if (runs && !row.hasLedger) lines.push("这台电脑的客户端只记录活动时段");
  const turns = b.turns.flatMap(t => {
    if (t.kind === "wait") return [`${hm(t.s)} 等你：${clip(sentence(t.prompt) || (t.outcome === "open" ? sentence(row.waitingFor) : "") || "处理请求", 34)}`];
    if (!row.hasLedger) return [];
    const own = said(row, t).text || sentence(replyText(t.reply ?? ""));
    return own && !ROUTINE_REQUESTS.has(own) ? [`${hm(t.s)} ${clip(own, 34)}`] : [];
  });
  lines.push(...(turns.length > 8 ? [...turns.slice(0, 7), `还有 ${turns.length - 7} 轮`] : turns));
  const events = b.turns.flatMap(t => (t.events ?? []).map(e => `${hm(e.ts)} ${e.label}`));
  if (events.length) lines.push(events.slice(-4).join(" · "));
  return lines.join("\n");
}
/** Text width in px for a role: bar text, card title, card time (monospace) or a list line. */
export type Measure = (text: string, kind?: "bar" | "title" | "time" | "list") => number;
/** The longest text of the first group that fits; when none does, that group's shortest cut short with "…"
 *  (four characters at least, else nothing). */
export function fitText(groups: string[][], width: number, measure: Measure, kind: "bar" | "title" = "bar") {
  const group = groups.find(g => g.length);
  if (!group) return "";
  return group.find(c => measure(c, kind) <= width) ?? ellipsis(group[group.length - 1], width, measure, kind);
}
export function ellipsis(text: string, width: number, measure: Measure, kind: "bar" | "title" = "bar") {
  const chars = [...text], cut = (n: number) => chars.slice(0, n).join("").trimEnd() + "…";
  let lo = 0, hi = chars.length - 1;
  while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (measure(cut(mid), kind) <= width) lo = mid; else hi = mid - 1; }
  return lo >= 4 ? cut(lo) : "";
}

export interface CardLayout {
  b: Block; x: number; w: number; bar: number; mode: "full" | "title" | "strip";
  title: string; time: string; showTime: boolean; items: string[]; now: string; wait: string; height: number;
}
/** One line per session: a card never reaches past the next block, a folded break or the chart edge,
 *  and a narrow card drops its list, then its title. */
export function layoutCards(row: RowFacts, list: Block[], scale: TimelineScale, measure: Measure, time: (b: Block) => string) {
  const xs = list.map(b => scale.x(b.s));
  return list.map((b, i): CardLayout => {
    const x = xs[i], bar = Math.max(4, scale.x(b.e) - x);
    const fold = scale.parts.find(p => p.gap && p.x >= x);
    const limit = Math.min(i + 1 < list.length ? xs[i + 1] - CARD_GAP : scale.width, fold ? fold.x - 6 : scale.width) - x;
    const w = Math.max(4, Math.min(Math.max(bar, CARD_MIN), limit));
    const content = cardContent(row, b), label = time(b);
    let title = fitText(content.titles, w - 22 - measure(label, "time") - 8, measure, "title"), showTime = true;
    if (!title) { title = fitText(content.titles, w - 22, measure, "title"); showTime = false; }
    // A card too narrow for a list shows its title, and one too narrow for any title only its strip.
    const mode = w >= LIST_MIN ? "full" : w >= TITLE_MIN && title ? "title" : "strip";
    // A list line that repeats the title says nothing new. The last reply ends a list that holds nothing
    // but team messages, or fills an empty one.
    let items = content.items.filter(v => v !== title);
    const reply = lastReply(b);
    if (reply && reply !== title && items.every(v => TEAM_LINE.test(v))) items = [...items, reply];
    const shown = items.length > 4 ? [...items.slice(0, 3), `还有 ${items.length - 3} 项`] : items;
    const now = blockTone(row, b) === "live" ? content.now : "";
    const lines = mode === "full" ? [...shown, ...(now ? ["正在：" + now] : []), ...(content.wait ? ["等你：" + content.wait] : [])]
      .reduce((n, text) => n + Math.min(2, Math.max(1, Math.ceil(measure(text, "list") / Math.max(40, w - 34)))), 0) : 0;
    const full = mode === "full";
    return { b, x, w, bar, mode, title, time: label, showTime, items: full ? shown : [], now: full ? now : "", wait: full ? content.wait : "",
      height: mode === "strip" ? 6 : 52 + lines * LINE };
  });
}

/** How the session list names a session and nests it: workers and forks under their lead. */
export interface RowName { title: string; parent?: CliSessionKey | null }
type Arranged<T> = T & { depth: number };
/** Waiting sessions first, then running ones, each by latest activity; a lead keeps its workers right under it
 *  and moves with the most urgent of them. Titles follow the session list. */
export function arrangeRows<T extends { key: CliSessionKey; title: string; state: string; turns?: TimelineSegment[] }>(
  rows: T[], names?: (key: CliSessionKey) => RowName | undefined): Arranged<T>[] {
  const named = rows.map(r => ({ ...r, title: names?.(r.key)?.title || requestText(r.title) || r.title }));
  const keys = new Set(named.map(r => r.key));
  const parent = new Map<CliSessionKey, CliSessionKey | undefined>();
  for (const r of named) { const p = names?.(r.key)?.parent; parent.set(r.key, p && p !== r.key && keys.has(p) ? p : undefined); }
  // A loop would hide every session in it: cut it where it closes.
  for (const r of named) {
    const seen = new Set<CliSessionKey>([r.key]);
    for (let p = parent.get(r.key); p; p = parent.get(p)) {
      if (seen.has(p)) { parent.set(r.key, undefined); break; }
      seen.add(p);
    }
  }
  const children = new Map<CliSessionKey | undefined, T[]>();
  for (const r of named) children.set(parent.get(r.key), [...(children.get(parent.get(r.key)) ?? []), r]);
  const rank = (r: T) => r.state === "waiting" ? 0 : r.state === "running" ? 1 : 2;
  const latest = (r: T) => Math.max(0, ...(r.turns ?? []).map(t => t.e));
  const group = new Map<CliSessionKey, { rank: number; latest: number }>();
  const weigh = (r: T): { rank: number; latest: number } => {
    const known = group.get(r.key);
    if (known) return known;
    const own = { rank: rank(r), latest: latest(r) };
    for (const c of children.get(r.key) ?? []) { const g = weigh(c); own.rank = Math.min(own.rank, g.rank); own.latest = Math.max(own.latest, g.latest); }
    group.set(r.key, own);
    return own;
  };
  const order = (list: T[]) => [...list].sort((a, b) => weigh(a).rank - weigh(b).rank || weigh(b).latest - weigh(a).latest);
  const out: Arranged<T>[] = [];
  const visit = (r: T, depth: number) => {
    out.push({ ...r, depth });
    for (const c of order(children.get(r.key) ?? [])) visit(c, Math.min(depth + 1, 3));
  };
  for (const r of order(children.get(undefined) ?? [])) visit(r, 0);
  return out;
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
