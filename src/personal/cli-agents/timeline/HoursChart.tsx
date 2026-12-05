import { summaryLines, SummaryText } from "../SessionSummary";
import { useMemo } from "react";
import { HOUR_MS, type HourRow, type TimelineSegment } from "../../../../shared/cli-timeline";
import { buildScale, candidates, cardWidth, cardContent, scaleTicks } from "./timeline-model";
import type { Range } from "./RangePicker";
const font = "500 12px system-ui";
let ctx: CanvasRenderingContext2D | null;
function measure(s: string) {
  ctx ??= document.createElement("canvas").getContext("2d");
  if (!ctx) return s.length * 12;
  ctx.font = font;
  return ctx.measureText(s).width;
}
const hm = (ts: number) => new Date(ts + 8*HOUR_MS).toISOString().slice(11,16);
function details(t: TimelineSegment) {
  return [...(t.plan?.done ?? []), ...(t.events ?? []).map(e => e.label),
    ...(t.outcome === "open" && t.plan?.doing ? ["正在："+t.plan.doing] : [])];
}
export function HoursChart({rows, range, now, expanded, toggle, select}: {
  rows: HourRow[]; range: Range; now: number; expanded: Set<string>; toggle(key: string): void; select(key: HourRow["key"]): void
}) {
  const scale = useMemo(() => buildScale(rows.flatMap(r => r.turns),range.from,range.to,now),[rows,range,now]);
  const ticks = scaleTicks(scale);
  const nowX = now >= range.from && now <= range.to ? scale.x(now) : null;
  return <div className="timeline-grid" style={{gridTemplateColumns:`var(--name) ${scale.width}px`}}>
    <div className="timeline-name timeline-axis timeline-corner">会话</div>
    <div className="timeline-axis timeline-track">{ticks.map(t => <span className="timeline-tick" style={{left:scale.x(t.ts)}} key={t.ts}>{t.label}</span>)}
      {scale.parts.filter(p=>p.gap).map(p=><span key={p.s} className="timeline-gap-label" style={{left:p.x,width:p.width}}>{Math.round((p.e-p.s)/HOUR_MS)} 小时</span>)}</div>
    {rows.map(row => {
      const open = expanded.has(row.key);
      const maxLines = Math.max(0,...row.turns.map(t=>details(t).length));
      const height = open ? 62+Math.min(8,maxLines)*20 : 50;
      return <div className="timeline-row" key={row.key}>
        <button className="timeline-name" title={row.summary && summaryLines(row.summary).join("\n")} aria-expanded={open} onClick={()=>toggle(row.key)}><span aria-hidden>{open?"▾":"▸"}</span> {row.title}</button>
        <div className="timeline-session-track">
          {open && row.summary && <div className="timeline-sticky-summary"><SummaryText summary={row.summary}/></div>}
          <div className="timeline-track" style={{height}}>
          {scale.parts.filter(p=>p.gap).map(p=><div key={p.s} className="timeline-gap" style={{left:p.x,width:p.width}}/>)}
          {nowX !== null && <i className="timeline-now-line" style={{left:nowX}} />}
          {row.turns.map((t,i) => {
            const x = scale.x(t.s), next = row.turns[i+1];
            const available = cardWidth(scale,t.s,next?.s);
            const duration = Math.min(available,Math.max(2,scale.x(t.e)-x));
            const width = open ? Math.min(available, Math.max(duration,220)) : duration;
            if (width <= 0) return null;
            const labels = candidates(t), {title, showList} = cardContent(labels,width,open,measure);
            const state = t.kind === "wait" ? "wait" : t.outcome === "open" && t.e >= now-1000 ? "live" : "done";
            return <button key={t.id} className={open?"timeline-card":"timeline-bar"} data-tone={state}
              style={{left:x,width}} title={[hm(t.s)+"–"+hm(t.e), labels[0]].filter(Boolean).join(" · ")} onClick={()=>select(row.key)}>
              {open && <i className="timeline-ribbon" style={{width:duration}} />}
              {title && <strong>{title}</strong>}
              {showList && <ul>{details(t).map((v,n)=><li key={n}>{v}</li>)}</ul>}
            </button>;
          })}
        </div></div></div>;
    })}
  </div>;
}
