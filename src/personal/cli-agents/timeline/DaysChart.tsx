import { memo, type CSSProperties } from "react";
import type { DayRow } from "../../../../shared/cli-timeline";
import { hoverTip, type TipApi } from "./HoursChart";
import { duration, md, summaryTip, weekday } from "./timeline-model";

/** Days level: one column per day and a block where the session did anything. Picking a day opens it by the hour. */
export const DaysChart = memo(function DaysChart({ rows, days, today, openDay, select, tip }: {
  rows: (DayRow & { depth: number })[]; days: string[]; today: string; openDay(day: string): void; select(key: DayRow["key"]): void; tip: TipApi;
}) {
  const columns = { "--tl-days": days.length } as CSSProperties;
  return <div className="tl-gantt is-days" style={{ "--tl-chart-w": `minmax(${days.length * 92}px, 1fr)` } as CSSProperties}>
    <div className="tl-axis">
      <div className="tl-name tl-axis-name"><span>会话</span></div>
      <div className="tl-days tl-days-head" style={columns}>
        {days.map(d => <button type="button" key={d} className={"tl-day-head" + (d === today ? " is-today" : "")} aria-label={`按小时查看${md(d)}`}
          onClick={() => openDay(d)}><strong>{md(d)}</strong><small>{d === today ? "今天" : "周" + weekday(d)}</small></button>)}
      </div>
    </div>
    <div className="tl-body">
      {rows.map(row => <div className={"tl-row" + (row.depth ? " is-child" : "")} key={row.key}>
        <div className="tl-name" style={row.depth ? { "--tl-depth": row.depth } as CSSProperties : undefined}>
          <button type="button" className="tl-name-btn" onClick={() => select(row.key)}
            {...(row.summary || row.title.length > 12 ? hoverTip(tip, () => summaryTip(row.title, row.summary)) : {})}>
            <span className="tl-name-text">{row.title}</span></button>
        </div>
        <div className="tl-days" style={columns}>
          {days.map(d => {
            const stats = row.days.find(v => v.date === d);
            if (!stats) return <span key={d} className="tl-day is-empty" />;
            const kind = d === today && row.state === "waiting" ? "wait" : d === today && row.state === "running" ? "live" : "done";
            const text = `${md(d)} · ${stats.turns} 段活动 · 共 ${duration(stats.activeMs)}`;
            return <button type="button" key={d} className={"tl-day k-" + kind} aria-label={`${row.title}，${text}，按小时查看`}
              {...hoverTip(tip, () => text)}
              onClick={() => { tip.hide(); openDay(d); }} />;
          })}
        </div>
      </div>)}
    </div>
  </div>;
});
