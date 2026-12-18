import { ChevronRight, Sparkles } from "lucide-react";
import { memo, useCallback, useMemo, type CSSProperties, type KeyboardEvent, type PointerEvent as ReactPointerEvent } from "react";
import { shanghaiDate, type HourRow, type SessionSummary } from "../../../../shared/cli-timeline";
import { measure } from "./measure";
import { barCandidates, blockTone, blocks, breakLabel, describeBlock, fitText, hm, layoutCards, relativeDay, scaleTicks, summaryTip, tone,
  type Block, type TimelineScale } from "./timeline-model";

export interface TipApi { show(target: Element, text: string): void; hide(): void }
/** Hover tips follow a mouse only: a tap would leave one hanging on a touch screen. */
export function hoverTip(tip: TipApi, text: () => string) {
  return {
    onPointerEnter: (e: ReactPointerEvent<Element>) => { if (e.pointerType === "mouse") tip.show(e.currentTarget, text()); },
    onPointerLeave: () => tip.hide(),
  };
}
/** A row as the chart shows it: named and nested the way the session list does. */
export type HourRowView = HourRow & { depth: number };

/** Hours level: names on the left, every session's stretches of work on one time line that skips idle hours.
 *  `viewLeft` is how far the chart is scrolled, so a bar partly under the names words itself for what shows. */
export const HoursChart = memo(function HoursChart({ rows, scale, now, today, expanded, compact = false, viewLeft = 0, toggle, toggleAll, select, tip }: {
  rows: HourRowView[]; scale: TimelineScale; now: number; today: string; expanded: Set<string>; compact?: boolean; viewLeft?: number;
  toggle(key: string): void; toggleAll(): void; select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const ticks = useMemo(() => scaleTicks(scale), [scale]);
  const breaks = scale.parts.filter(p => p.gap);
  const showNow = now >= scale.start && now <= scale.end, nowX = scale.x(now);
  const allOpen = rows.length > 0 && rows.every(r => expanded.has(r.key));
  const at = (x: number) => `calc(var(--tl-name-w) + var(--tl-gap) + ${x}px)`;
  const day = useCallback((ts: number) => shanghaiDate(ts) === today ? "" : relativeDay(shanghaiDate(ts), today) + " ", [today]);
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
        viewLeft={viewLeft} toggle={toggle} select={select} tip={tip} />)}
      {breaks.map(p => <i key={"g" + p.s} className="tl-break" style={{ left: at(p.x), width: p.width }} />)}
      {ticks.filter(t => hm(t.ts) === "00:00").map(t => <i key={"d" + t.ts} className="tl-midnight" style={{ left: at(scale.x(t.ts)) }} />)}
      {showNow && <i className="tl-now" style={{ left: at(nowX) }} />}
    </div>
  </div>;
});

const Row = memo(function Row({ row, open, compact, scale, now, day, viewLeft, toggle, select, tip }: {
  row: HourRowView; open: boolean; compact: boolean; scale: TimelineScale; now: number; day(ts: number): string; viewLeft: number;
  toggle(key: string): void; select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const list = useMemo(() => blocks(row.turns), [row.turns]);
  const time = useCallback((b: Block) => {
    const ongoing = blockTone(row, b) === "live" || tone(row, b.turns[b.turns.length - 1]) === "wait";
    return `${day(b.s)}${hm(b.s)}–${ongoing ? "现在" : hm(b.e)}`;
  }, [row, day]);
  const describe = useCallback((b: Block) => describeBlock(row, b, time(b)), [row, time]);
  // A phone's narrow name column has no room for the summary; the detail card shows it there.
  const summary = open && !compact ? row.summary : undefined;
  const nameTip = !summary && (!!row.summary || row.title.length > 12);
  return <div className={"tl-row" + (open ? " is-open" : "") + (row.depth ? " is-child" : "")}>
    <div className="tl-name" style={row.depth ? { "--tl-depth": row.depth } as CSSProperties : undefined}>
      <button type="button" className="tl-name-btn" aria-expanded={open} onClick={() => toggle(row.key)}
        {...(nameTip ? hoverTip(tip, () => summaryTip(row.title, row.summary)) : {})}>
        <ChevronRight className="tl-chev" size={14} aria-hidden /><span className="tl-name-text">{row.title}</span>
      </button>
      {summary && <Summary summary={summary} />}
    </div>
    {open ? <Cards row={row} list={list} scale={scale} time={time} describe={describe} select={select} tip={tip} />
      : <Bars row={row} list={list} scale={scale} now={now} viewLeft={viewLeft} describe={describe} select={select} tip={tip} />}
  </div>;
});

/** The saved session summary, beside the cards of an expanded row. */
export function Summary({ summary }: { summary: SessionSummary }) {
  return <div className="tl-summary">
    <p className="tl-summary-goal"><Sparkles size={11} aria-hidden />{summary.goal}</p>
    {summary.now && <p><b>当前</b>{summary.now}</p>}
    {summary.next && <p><b>下一步</b>{summary.next}</p>}
  </div>;
}

/** A wait inside a block, striped where it sits. */
function Waits({ row, b, left, scale, className }: { row: HourRow; b: Block; left: number; scale: TimelineScale; className: string }) {
  if (b.turns.every(t => t.kind === "wait")) return null;
  return <>{b.turns.filter(t => t.kind === "wait").map(t => <i key={t.id} className={`${className} k-${tone(row, t)}`}
    style={{ left: scale.x(t.s) - left, width: Math.max(3, scale.x(t.e) - scale.x(t.s)) }} />)}</>;
}

function Bars({ row, list, scale, now, viewLeft, describe, select, tip }: {
  row: HourRowView; list: Block[]; scale: TimelineScale; now: number; viewLeft: number; describe(b: Block): string;
  select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const groups = useMemo(() => list.map(b => row.hasLedger || b.turns.every(t => t.kind === "wait") ? barCandidates(row, b) : []), [row, list]);
  const labels = useMemo(() => list.map(describe), [list, describe]);
  const active = row.online && (row.state === "running" || row.state === "waiting");
  const start = list.length ? scale.x(list[0].s) : 0;
  const end = list.length ? scale.x(active ? Math.min(now, scale.end) : list[list.length - 1].e) : 0;
  return <div className="tl-track">
    {end - start > 6 && <i className="tl-base" style={{ left: start, width: end - start }} />}
    {list.map((b, i) => {
      const left = scale.x(b.s), width = Math.max(4, scale.x(b.e) - left);
      // Under the pinned names only the rest of the bar shows, and the text stops before a striped wait.
      const from = Math.max(left, viewLeft), wait = b.turns.find(t => t.kind === "wait" && scale.x(t.s) > from + 8);
      const room = (wait && b.turns.some(t => t.kind === "run") ? scale.x(wait.s) : left + width) - from - 16;
      const text = fitText(groups[i], room, measure), label = labels[i];
      return <button type="button" key={b.id} className={"tl-bar k-" + blockTone(row, b)} style={{ left, width }} aria-label={label.replace(/\n/g, "，")}
        {...hoverTip(tip, () => label)} onFocus={e => { if (e.currentTarget.matches(":focus-visible")) tip.show(e.currentTarget, label); }} onBlur={tip.hide}
        onClick={() => { tip.hide(); select(row.key); }}>
        <Waits row={row} b={b} left={left} scale={scale} className="tl-bar-wait" />
        {text && <span className="tl-bar-text">{text}</span>}
      </button>;
    })}
  </div>;
}

const Cards = memo(function Cards({ row, list, scale, time, describe, select, tip }: {
  row: HourRowView; list: Block[]; scale: TimelineScale; time(b: Block): string; describe(b: Block): string;
  select(key: HourRow["key"]): void; tip: TipApi;
}) {
  const cards = layoutCards(row, list, scale, measure, time);
  const height = Math.max(36, ...cards.map(c => c.height)) + 20;
  const open = (e: KeyboardEvent) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); select(row.key); } };
  return <div className="tl-track is-open" style={{ height }}>
    {cards.map(c => {
      const label = describe(c.b);
      return <div role="button" tabIndex={0} key={c.b.id} className={`tl-card k-${blockTone(row, c.b)} m-${c.mode}${c.wait ? " has-wait" : ""}`}
        style={{ left: c.x, width: c.w }} aria-label={label.replace(/\n/g, "，")} onKeyDown={open}
        {...(c.mode === "full" ? {} : hoverTip(tip, () => label))} onClick={() => { tip.hide(); select(row.key); }}>
        <i className="tl-card-strip" style={{ width: Math.min(c.bar, c.w) }}>
          <Waits row={row} b={c.b} left={c.x} scale={scale} className="tl-strip-wait" />
        </i>
        {c.mode !== "strip" && <div className="tl-card-body">
          <div className="tl-card-head">
            <span className="tl-card-title">{c.title || (row.hasLedger ? "" : "活动时段")}</span>
            {c.showTime && <span className="tl-card-time">{c.time}</span>}
          </div>
          {(c.items.length > 0 || !!c.now || !!c.wait) && <ul className="tl-card-list">
            {c.items.map((v, i) => <li key={i}>{v}</li>)}
            {c.now && <li className="is-now"><i className="tl-pulse" aria-hidden />正在：{c.now}</li>}
            {c.wait && <li className="is-wait">等你：{c.wait}</li>}
          </ul>}
        </div>}
      </div>;
    })}
  </div>;
});
