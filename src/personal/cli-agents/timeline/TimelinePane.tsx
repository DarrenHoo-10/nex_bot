import { useEffect, useRef, useState } from "react";
import type { CliSessionKey } from "../../../../shared/cli-agents";
import { shanghaiDate, type CliTimeline } from "../../../../shared/cli-timeline";
import { fetchTimeline, cliErrorText } from "../api";
import type { CliStream } from "../stream";
import { HoursChart } from "./HoursChart";
import { DaysChart } from "./DaysChart";
import { RangePicker, recent, singleDay, type Range } from "./RangePicker";
import { toggleAll } from "./timeline-model";
import "./timeline.css";

export function TimelinePane({stream,onSelect,onBack,onModelSettings}: {onModelSettings?(): void; stream: CliStream; onSelect(k: CliSessionKey): void; onBack(): void}) {
  const [range,setRange] = useState<Range>(()=>recent());
  const [data,setData] = useState<CliTimeline>(), [error,setError] = useState("");
  const [expanded,setExpanded] = useState(new Set<string>());
  const [refresh,reload] = useState(0);
  const [clock,setClock] = useState(Date.now);
  const drag = useRef<{x:number;y:number;left:number;top:number;dragged:boolean} | null>(null);
  const suppressClick = useRef(false);
  useEffect(()=>{
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = stream.on(evt=>{
      if (evt.type === "message" && (evt.message.type === "list.delta" || evt.message.type === "list") && !timer)
        timer = setTimeout(()=>{ timer=undefined; reload(n=>n+1); },5000);
    });
    return ()=>{off(); clearTimeout(timer);};
  },[stream]);
  useEffect(()=>{
    if (!range.live) return;
    const tick = setInterval(()=>setClock(Date.now()),60000);
    return ()=>clearInterval(tick);
  },[range.live]);
  const to = range.live ? Math.max(range.to,clock) : range.to;
  const from = to-(range.to-range.from);
  useEffect(()=>{
    const abort = new AbortController();
    setError("");
    fetchTimeline(from,to,abort.signal).then(next=>{if (!abort.signal.aborted) setData(next);})
      .catch(e=>{if (!abort.signal.aborted) setError(cliErrorText(e,"时间线读取失败"));});
    return ()=>abort.abort();
  },[from,to,refresh]);
  function choose(r:Range) { setData(undefined); setRange(r); }
  function move(direction:number) {
    const delta = (to-from)*direction;
    choose({ from:from+delta,to:to+delta,label:shanghaiDate(from+delta)+" – "+shanghaiDate(to+delta-1) });
  }
  const keys = data?.sessions.map(r=>r.key) ?? [];
  return <section className="session-timeline">
    <header><button className="timeline-back" onClick={onBack} aria-label="返回会话目录">‹</button><h2>时间线</h2>
      <div className="timeline-navigation"><button aria-label="上一时段" onClick={()=>move(-1)}>‹</button><button onClick={()=>choose(recent())}>现在</button>
      <button aria-label="下一时段" disabled={to>=Date.now()-60000} onClick={()=>move(1)}>›</button></div>
      <RangePicker range={range} onChange={choose}/>
      {data?.summaryModel !== undefined && <button onClick={onModelSettings}>{data.summaryModel ? "摘要 · "+data.summaryModel : "设置摘要模型"}</button>}
      {data?.level === "hours" && keys.length > 0 && <button onClick={()=>setExpanded(toggleAll(keys,expanded))}>{keys.every(k=>expanded.has(k))?"全部收起":"全部展开"}</button>}
    </header>
    {error && <p role="alert">{error} <button onClick={()=>reload(n=>n+1)}>重试</button></p>}
    {!error && !data && <p role="status">正在读取…</p>}
    {data && !keys.length && <p>所选时段没有活动</p>}
    {data && !!keys.length && <div className="timeline-scroll" onPointerDown={e=>{
      suppressClick.current=false;
      if(e.pointerType!=="mouse" || e.button!==0) return;
      drag.current={x:e.clientX,y:e.clientY,left:e.currentTarget.scrollLeft,top:e.currentTarget.scrollTop,dragged:false};
    }} onPointerMove={e=>{
      const d=drag.current;
      if(!d || !e.buttons) return;
      const dx=e.clientX-d.x,dy=e.clientY-d.y;
      if(!d.dragged && Math.hypot(dx,dy)<5) return;
      d.dragged=true; e.currentTarget.setPointerCapture(e.pointerId);
      e.currentTarget.scrollTo(d.left-dx,d.top-dy);
    }} onPointerUp={()=>{suppressClick.current=!!drag.current?.dragged;drag.current=null;}} onPointerCancel={()=>{drag.current=null;}}
    onClickCapture={e=>{if(suppressClick.current){e.stopPropagation();suppressClick.current=false;}}}>
      {data.level==="hours"?<HoursChart rows={data.sessions} range={{...range,from,to}} now={range.live ? to : data.now} expanded={expanded}
        select={onSelect} toggle={k=>setExpanded(old=>{const next=new Set(old);if(next.has(k)) next.delete(k);else next.add(k);return next;})}/>
        :<DaysChart rows={data.sessions} days={data.days} open={day=>choose(singleDay(day))}/>}
    </div>}
  </section>;
}
