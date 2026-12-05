import { summaryLines } from "../SessionSummary";
import type { DayRow } from "../../../../shared/cli-timeline";
export function DaysChart({rows,days,open}: {rows: DayRow[]; days: string[]; open(day: string): void}) {
  return <div className="timeline-grid" style={{gridTemplateColumns:`var(--name) repeat(${days.length}, minmax(86px,1fr))`}}>
    <div className="timeline-name timeline-axis timeline-corner">会话</div>
    {days.map(d=><button className="timeline-axis" key={d} onClick={()=>open(d)}>{d.slice(5)}</button>)}
    {rows.map(row=><div className="timeline-row" key={row.key}><span className="timeline-name" title={row.summary && summaryLines(row.summary).join("\n")}>{row.title}</span>
      {days.map(d=><div className="timeline-day" key={d}>{row.days.some(v=>v.date===d) &&
        <button aria-label={row.title+" "+d} onClick={()=>open(d)} />}</div>)}
    </div>)}
  </div>;
}
