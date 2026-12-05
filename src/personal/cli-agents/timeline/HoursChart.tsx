import { ChevronRight, Sparkles } from "lucide-react";
import { memo, useMemo, type CSSProperties, type KeyboardEvent, type PointerEvent as ReactPointerEvent } from "react";
import { shanghaiDate, type HourRow, type SessionSummary, type TimelineSegment } from "../../../../shared/cli-timeline";
import { measure } from "./measure";
import { barCandidates, breakLabel, cardContent, duration, fitText, hm, layoutCards, relativeDay, scaleTicks, summaryTip, tone,
  type TimelineScale } from "./timeline-model";

export interface TipApi { show(target: Element, text: string): void; hide(): void }
/** Hover tips follow a mouse only: a tap would leave one hanging on a touch screen. */
export function hoverTip(tip: TipApi, text: () => string) {
  return {
    onPointerEnter: (e: ReactPointerEvent<Element>) => { if (e.pointerType === "mouse") tip.show(e.currentTarget, text()); },
    onPointerLeave: () => tip.hide(),
  };
}

/** Hours level: names on the left, every turn on one shared time line that skips idle stretches. */
export const HoursChart = memo(function HoursChart({ rows, scale, now, today, expanded, compact = false, toggle, toggleAll, select, tip }: {
  rows: HourRow[]; scale: TimelineScale; now: number; today: string; expanded: Set<string>; compact?: boolean;
  toggle(key: string): void; toggleAll(): void; select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const ticks = useMemo(() => scaleTicks(scale), [scale]);
  const breaks = scale.parts.filter(p => p.gap);
  const showNow = now >= scale.start && now <= scale.end, nowX = scale.x(now);
  const allOpen = rows.length > 0 && rows.every(r => expanded.has(r.key));
  const at = (x: number) => `calc(var(--tl-name-w) + var(--tl-gap) + ${x}px)`;
  const day = (ts: number) => shanghaiDate(ts) === today ? "" : relativeDay(shanghaiDate(ts), today) + " ";
  return <div className="tl-gantt" style={{ "--tl-chart-w": scale.width + "px" } as CSSProperties}>
    <div className="tl-axis">
      <div className="tl-name tl-axis-name">
        <span>会话</span>
        {rows.length > 0 && <button type="button" className="tl-all" onClick={toggleAll}>{allOpen ? "全部收起" : "全部展开"}</button>}
      </div>
      <div className="tl-axis-track">
        {ticks.map(t => {
          const x = scale.x(t.ts);
          return <span key={t.ts} className={"tl-tick" + (t.major ? " is-major" : "") + (x < 30 ? " is-first" : x > scale.width - 30 ? " is-last" : "")}
            style={{ left: x, visibility: showNow && Math.abs(x - nowX) < 44 ? "hidden" : undefined }}>{t.label}</span>;
        })}
        {breaks.map(p => <span key={"b" + p.s} className="tl-break-label" style={{ left: p.x, width: p.width }}
          {...hoverTip(tip, () => [`${day(p.s)}${hm(p.s)} – ${day(p.e)}${hm(p.e)}`, "这段时间没有会话活动，已折叠"].join("\n"))}>{breakLabel(p)}</span>)}
        {showNow && <span className="tl-now-tag" style={{ left: nowX }}>{hm(now)}</span>}
      </div>
    </div>
    <div className="tl-body">
      {rows.map(row => <Row key={row.key} row={row} open={expanded.has(row.key)} compact={compact} scale={scale} now={now} day={day}
        toggle={toggle} select={select} tip={tip} />)}
      {breaks.map(p => <i key={"g" + p.s} className="tl-break" style={{ left: at(p.x), width: p.width }} />)}
      {ticks.filter(t => hm(t.ts) === "00:00").map(t => <i key={"d" + t.ts} className="tl-midnight" style={{ left: at(scale.x(t.ts)) }} />)}
      {showNow && <i className="tl-now" style={{ left: at(nowX) }} />}
    </div>
  </div>;
});

function Row({ row, open, compact, scale, now, day, toggle, select, tip }: {
  row: HourRow; open: boolean; compact: boolean; scale: TimelineScale; now: number; day(ts: number): string;
  toggle(key: string): void; select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const time = (t: TimelineSegment) => {
    const ongoing = tone(row, t) === "live" || (t.kind === "wait" && t.outcome === "open");
    return `${day(t.s)}${hm(t.s)}–${ongoing ? "现在" : hm(t.e)}`;
  };
  const describe = (t: TimelineSegment, lines: string[]) => [
    `${time(t)} · ${t.kind === "wait" ? "等你 " : ""}${duration(t.e - t.s)}`,
    ...lines,
    ...(t.kind === "run" && !row.hasLedger ? ["这台电脑的客户端只记录活动时段"] : []),
    ...(t.events?.length ? [t.events.map(e => `${hm(e.ts)} ${e.label}`).join(" · ")] : []),
  ].filter(Boolean).join("\n");
  // A phone's narrow name column has no room for the summary; the detail card shows it there.
  const summary = open && !compact ? row.summary : undefined;
  const nameTip = !summary && (!!row.summary || row.title.length > 12);
  return <div className={"tl-row" + (open ? " is-open" : "")}>
    <div className="tl-name">
      <button type="button" className="tl-name-btn" aria-expanded={open} onClick={() => toggle(row.key)}
        {...(nameTip ? hoverTip(tip, () => summaryTip(row.title, row.summary)) : {})}>
        <ChevronRight className="tl-chev" size={14} aria-hidden /><span className="tl-name-text">{row.title}</span>
      </button>
      {summary && <Summary summary={summary} />}
    </div>
    {open ? <Cards row={row} scale={scale} time={time} describe={describe} select={select} tip={tip} />
      : <Bars row={row} scale={scale} now={now} describe={describe} select={select} tip={tip} />}
  </div>;
}

/** The saved session summary, beside the cards of an expanded row. */
export function Summary({ summary }: { summary: SessionSummary }) {
  return <div className="tl-summary">
    <p className="tl-summary-goal"><Sparkles size={11} aria-hidden />{summary.goal}</p>
    {summary.now && <p><b>当前</b>{summary.now}</p>}
    {summary.next && <p><b>下一步</b>{summary.next}</p>}
  </div>;
}

function Bars({ row, scale, now, describe, select, tip }: {
  row: HourRow; scale: TimelineScale; now: number; describe(t: TimelineSegment, lines: string[]): string;
  select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const turns = row.turns;
  const active = row.online && (row.state === "running" || row.state === "waiting");
  const start = turns.length ? scale.x(turns[0].s) : 0;
  const end = turns.length ? scale.x(active ? Math.min(now, scale.end) : Math.max(...turns.map(t => t.e))) : 0;
  return <div className="tl-track">
    {end - start > 6 && <i className="tl-base" style={{ left: start, width: end - start }} />}
    {turns.map(t => {
      const left = scale.x(t.s), width = Math.max(4, scale.x(t.e) - left);
      const candidates = t.kind === "wait" || row.hasLedger ? barCandidates(row, t) : [];
      const text = fitText(candidates, width - 16, measure);
      const label = describe(t, candidates.slice(0, 1));
      return <button type="button" key={t.id} className={"tl-bar k-" + tone(row, t)} style={{ left, width }} aria-label={label.replace(/\n/g, "，")}
        {...hoverTip(tip, () => label)} onFocus={e => tip.show(e.currentTarget, label)} onBlur={tip.hide}
        onClick={() => { tip.hide(); select(row.key); }}>
        {text && <span className="tl-bar-text">{text}</span>}
      </button>;
    })}
  </div>;
}

function Cards({ row, scale, time, describe, select, tip }: {
  row: HourRow; scale: TimelineScale; time(t: TimelineSegment): string; describe(t: TimelineSegment, lines: string[]): string;
  select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const cards = layoutCards(row, row.turns, scale, measure, time);
  const height = Math.max(36, ...cards.map(c => c.height)) + 20;
  const open = (e: KeyboardEvent) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); select(row.key); } };
  return <div className="tl-track is-open" style={{ height }}>
    {cards.map(c => {
      const content = cardContent(row, c.t);
      const label = describe(c.t, [content.titles[0] ?? "", ...content.items.map(v => "· " + v), ...(c.now ? ["· 正在：" + c.now] : [])]);
      return <div role="button" tabIndex={0} key={c.t.id} className={`tl-card k-${tone(row, c.t)} m-${c.mode}`} style={{ left: c.x, width: c.w }}
        aria-label={label.replace(/\n/g, "，")} onKeyDown={open} {...(c.mode === "full" ? {} : hoverTip(tip, () => label))}
        onClick={() => { tip.hide(); select(row.key); }}>
        <i className="tl-card-strip" style={{ width: Math.min(c.bar, c.w) }} />
        {c.mode !== "strip" && <div className="tl-card-body">
          <div className="tl-card-head">
            <span className="tl-card-title">{c.title || (row.hasLedger ? "" : "活动时段")}</span>
            {c.showTime && <span className="tl-card-time">{c.time}</span>}
          </div>
          {(c.items.length > 0 || !!c.now) && <ul className="tl-card-list">
            {c.items.map((v, i) => <li key={i}>{v}</li>)}
            {c.now && <li className="is-now"><i className="tl-pulse" aria-hidden />正在：{c.now}</li>}
          </ul>}
        </div>}
      </div>;
    })}
  </div>;
}
