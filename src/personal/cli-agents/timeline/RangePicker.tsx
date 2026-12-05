import { useState } from "react";
import { DAY_MS, dayStart, shanghaiDate } from "../../../../shared/cli-timeline";

export interface Range { from: number; to: number; label: string; live?: boolean }
export function recent(now = Date.now(), days = 1): Range {
  return { from: now-days*DAY_MS, to: now, label: days === 1 ? "最近 24 小时" : "最近 "+days+" 天", live: true };
}
export function singleDay(date: string): Range {
  const from = dayStart(date);
  return { from, to: from+DAY_MS, label: date };
}
export function RangePicker({range,onChange}: { range: Range; onChange(r: Range): void }) {
  const [open,setOpen] = useState(false);
  const [first,setFirst] = useState(""), [last,setLast] = useState("");
  const today = shanghaiDate(Date.now());
  function choose(r: Range) { setOpen(false); onChange(r); }
  const days = (dayStart(last)-dayStart(first))/DAY_MS + 1;
  return <div className="timeline-range">
    <button aria-expanded={open} onClick={() => { setOpen(!open); setFirst(shanghaiDate(range.from)); setLast(shanghaiDate(range.to-1)); }}>{range.label} ▾</button>
    {open && <fieldset><div className="timeline-presets">{[recent(), { ...singleDay(today),label:"今天" },
      { ...singleDay(shanghaiDate(Date.now()-DAY_MS)),label:"昨天" },recent(Date.now(),3),recent(Date.now(),7)].map(r =>
        <button key={r.label} onClick={() => choose(r)}>{r.label}</button>)}</div>
      <label>开始日期<input type="date" value={first} max={today} onChange={e => setFirst(e.target.value)} /></label>
      <label>结束日期<input type="date" value={last} min={first} max={first ? shanghaiDate(Math.min(Date.now(),dayStart(first)+6*DAY_MS)) : today} onChange={e => setLast(e.target.value)} /></label>
      <button disabled={!(days >= 1 && days <= 7 && last <= today)} onClick={() => choose({from:dayStart(first),to:dayStart(last)+DAY_MS,label:first===last?first:first+" – "+last})}>应用</button>
    </fieldset>}
  </div>;
}
