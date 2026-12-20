import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import type { CliStatsOverviewResponse } from "../../../shared/cli-stats";
import { useStatsToday } from "./TokenActivityCalendar";
import { statsInsights, type InsightChart } from "./stats-insights";

/** 洞察: the overview's insights in a row that scrolls by card (docs/plans/2026-12-16-tone-ui-redesign.md §11.9).
 * No autoplay; ‹ › show only when the row overflows. Nothing renders without an insight. */
export function InsightCards({ data }: { data: CliStatsOverviewResponse }) {
  const today = useStatsToday();
  const items = useMemo(() => statsInsights(data, today), [data, today]);
  const track = useRef<HTMLDivElement>(null);
  const [edges, setEdges] = useState({ start: true, end: true });
  useEffect(() => {
    const element = track.current;
    if (!element) return;
    const measure = () => setEdges({ start: element.scrollLeft <= 1, end: element.scrollLeft + element.clientWidth >= element.scrollWidth - 1 });
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    element.addEventListener("scroll", measure, { passive: true });
    return () => { observer.disconnect(); element.removeEventListener("scroll", measure); };
  }, [items.length]);
  if (!items.length) return null;
  const step = (direction: 1 | -1) => {
    const element = track.current, card = element?.querySelector<HTMLElement>(".na-insight");
    if (!element || !card) return;
    const reduce = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    element.scrollBy({ left: direction * (card.offsetWidth + 12), behavior: reduce ? "auto" : "smooth" });
  };
  return <section className="na-insights" aria-label="洞察">
    <header>
      <strong>洞察</strong><span className="na-insights-count">{items.length}</span>
      {edges.start && edges.end ? null : <span className="na-insights-nav">
        <button type="button" aria-label="上一条" disabled={edges.start} onClick={() => step(-1)}><ChevronLeft size={15}/></button>
        <button type="button" aria-label="下一条" disabled={edges.end} onClick={() => step(1)}><ChevronRight size={15}/></button>
      </span>}
    </header>
    <div ref={track} className="na-insights-track">
      {items.map((item) => <article key={item.id} className="na-insight" data-insight={item.id}>
        <span className="na-insight-title">{item.title}</span>
        <strong className="na-insight-value" title={item.value}>{item.value}</strong>
        <span className="na-insight-sub">{item.sub}</span>
        <Chart chart={item.chart}/>
      </article>)}
    </div>
  </section>;
}

function Chart({ chart }: { chart: InsightChart }) {
  if (chart.kind === "line") {
    const max = Math.max(...chart.values, 1), last = chart.values.length - 1;
    const point = (value: number, index: number) => [(index / Math.max(last, 1)) * 100, 30 - (value / max) * 26] as const;
    const line = chart.values.map((value, index) => point(value, index).map((n) => n.toFixed(2)).join(",")).join(" ");
    const [endX, endY] = point(chart.values[last] ?? 0, last);
    return <div className="na-insight-chart is-line" aria-hidden="true"><div>
      <svg viewBox="0 0 100 32" preserveAspectRatio="none">
        <polygon points={`0,32 ${line} 100,32`}/>
        <polyline points={line} vectorEffect="non-scaling-stroke"/>
      </svg>
      <i style={{ left: `${endX}%`, top: `${(endY / 32) * 100}%` }}/>
    </div></div>;
  }
  if (chart.kind === "bars") {
    const max = Math.max(...chart.values, 1);
    return <div className="na-insight-chart is-bars" aria-hidden="true">
      {chart.values.map((value, index) => <span key={index} data-mark={index === chart.mark || undefined} style={{ height: `${Math.max(value > 0 ? 8 : 4, (value / max) * 100)}%` }}/>)}
    </div>;
  }
  if (chart.kind === "share") {
    return <div className="na-insight-chart is-share" aria-hidden="true">
      {chart.parts.map((part, index) => <span key={index} style={{ flexGrow: Math.max(part, 1.5) }}/>)}
    </div>;
  }
  return <div className="na-insight-chart is-dots" aria-hidden="true">
    {chart.values.map((on, index) => <span key={index} data-on={on || undefined}/>)}
  </div>;
}
