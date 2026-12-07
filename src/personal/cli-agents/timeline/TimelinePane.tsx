import { ArrowLeft, ChevronLeft, ChevronRight, Sparkles } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent } from "react";
import type { CliSessionKey } from "../../../../shared/cli-agents";
import { shanghaiDate, type CliTimeline } from "../../../../shared/cli-timeline";
import { cliErrorText, fetchTimeline } from "../api";
import type { CliStream } from "../stream";
import { DaysChart } from "./DaysChart";
import { HoursChart, type TipApi } from "./HoursChart";
import { setMeasureFamily } from "./measure";
import { RangePicker } from "./RangePicker";
import { HOUR_PX, arrangeRows, buildScale, rangeWindow, toggleAll, type RowName, type TimelineRange, type TimelineScale } from "./timeline-model";
import "./timeline.css";

const GAP = 16;
// Opening a session from a bar unmounts the pane; coming back finds the same range, rows and moment.
const memory: { range: TimelineRange; expanded: Set<string>; view?: { key: string; time: number; top: number } } = {
  range: { kind: "last24" }, expanded: new Set(),
};

/** `names` carries the session list's titles and nesting, so a worker reads as it does there and sits under its lead. */
export function TimelinePane({ stream, names, onSelect, onBack, onModelSettings }: {
  stream: CliStream; names?: ReadonlyMap<CliSessionKey, RowName>; onSelect(key: CliSessionKey): void; onBack(): void; onModelSettings?(): void;
}) {
  const [range, setRange] = useState<TimelineRange>(memory.range);
  const [clock, setClock] = useState(() => Date.now());
  const win = useMemo(() => rangeWindow(range, clock), [range, clock]);
  const rangeKey = JSON.stringify(range);
  const [result, setResult] = useState<{ key: string; data: CliTimeline }>();
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [expanded, setExpanded] = useState(memory.expanded);
  const [width, setWidth] = useState(0);
  const [dragging, setDragging] = useState(false);
  const [tip, setTip] = useState<{ x: number; y: number; below: boolean; text: string }>();
  // How far the chart is scrolled, in steps of 8px, so bars partly under the names re-word themselves.
  const [viewLeft, setViewLeft] = useState(0);
  const frame = useRef(0);
  const section = useRef<HTMLElement>(null), scroller = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; y: number; left: number; top: number } | null>(null);
  const placed = useRef(""), shown = useRef<{ key: string; scale: TimelineScale } | undefined>(undefined);

  const tipApi = useMemo<TipApi>(() => ({
    show(target, text) {
      // Positioned inside the pane: a glass ancestor's backdrop filter would offset a fixed element.
      const host = section.current?.getBoundingClientRect();
      if (!host) return;
      const r = target.getBoundingClientRect(), below = r.top - host.top < Math.max(150, host.height * 0.35);
      const edge = Math.min(176, host.width / 2), center = r.left - host.left + Math.min(r.width, 360) / 2;
      setTip({ x: Math.max(edge, Math.min(host.width - edge, center)), y: (below ? r.bottom : r.top) - host.top, below, text });
    },
    hide() { setTip(undefined); },
  }), []);

  useEffect(() => { memory.range = range; }, [range]);
  useEffect(() => () => cancelAnimationFrame(frame.current), []);
  useEffect(() => { memory.expanded = expanded; }, [expanded]);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = stream.on(evt => {
      if (evt.type === "message" && (evt.message.type === "list.delta" || evt.message.type === "list") && !timer)
        timer = setTimeout(() => { timer = undefined; setRefresh(n => n + 1); }, 5000);
    });
    return () => { off(); clearTimeout(timer); };
  }, [stream]);
  useEffect(() => {
    if (!win.live) return;
    const tick = setInterval(() => setClock(Date.now()), 60_000);
    return () => clearInterval(tick);
  }, [win.live]);
  useEffect(() => {
    const abort = new AbortController();
    fetchTimeline(win.from, win.to, abort.signal)
      .then(data => { if (!abort.signal.aborted) { setResult({ key: rangeKey, data }); setError(""); } })
      .catch(e => { if (!abort.signal.aborted) setError(cliErrorText(e, "时间线读取失败")); });
    return () => abort.abort();
  }, [win.from, win.to, rangeKey, refresh]);
  useLayoutEffect(() => {
    const el = section.current;
    if (!el) return;
    setMeasureFamily(getComputedStyle(el).fontFamily);
    setWidth(el.clientWidth);
    const observer = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  // Without vertical overflow a mouse wheel moves the time line sideways.
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const wheel = (e: WheelEvent) => {
      if (!el.classList.contains("is-hours") || e.ctrlKey || e.shiftKey || Math.abs(e.deltaX) >= Math.abs(e.deltaY)) return;
      if (el.scrollHeight > el.clientHeight + 1) return;
      el.scrollLeft += e.deltaY;
      e.preventDefault();
    };
    el.addEventListener("wheel", wheel, { passive: false });
    return () => el.removeEventListener("wheel", wheel);
  }, []);

  const data = result?.data, stale = !!result && result.key !== rangeKey;
  const nameWidth = width > 0 && width < 640 ? 132 : 216;
  const today = shanghaiDate(clock);
  const hourRows = useMemo(() => data?.level === "hours" ? arrangeRows(data.sessions, key => names?.get(key)) : [], [data, names]);
  const dayRows = useMemo(() => data?.level === "days" ? arrangeRows(data.sessions, key => names?.get(key)) : [], [data, names]);
  const keys = useMemo(() => hourRows.map(r => r.key), [hourRows]);
  const count = data ? data.sessions.length : 0;
  const scale = useMemo(() => data?.level === "hours"
    ? buildScale(data.sessions.flatMap(r => r.turns), win.from, win.to, win.live ? data.now : undefined) : undefined,
  [data, win.from, win.to, win.live]);
  const nowLeft = (el: HTMLElement) => scale && data ? Math.max(0, scale.x(data.now) - 0.85 * (el.clientWidth - nameWidth - GAP)) : 0;

  // A new range opens at its start, with "now" in view when it is live, or where it was left.
  useLayoutEffect(() => {
    const el = scroller.current;
    // Hidden (a phone shows the list first): position once the pane has a size.
    if (!el || !el.clientWidth || !data || stale || placed.current === rangeKey) return;
    placed.current = rangeKey;
    const view = memory.view?.key === rangeKey ? memory.view : undefined;
    el.scrollTop = view?.top ?? 0;
    el.scrollLeft = scale && view ? Math.max(0, scale.x(view.time)) : win.live ? nowLeft(el) : 0;
  });
  // A refresh may move the scale's start (the live window slides); keep the same moment at the left edge.
  useLayoutEffect(() => {
    const el = scroller.current, previous = shown.current;
    if (scale && !stale) shown.current = { key: rangeKey, scale };
    if (!el || !scale || stale || !previous || previous.scale === scale || previous.key !== rangeKey) return;
    el.scrollLeft = Math.max(0, scale.x(previous.scale.time(el.scrollLeft)));
  }, [scale, stale, rangeKey]);
  const remember = () => {
    const el = scroller.current, current = shown.current;
    if (el && current?.key === rangeKey && placed.current === rangeKey) memory.view = { key: rangeKey, time: current.scale.time(el.scrollLeft), top: el.scrollTop };
  };

  const selectRef = useRef(onSelect);
  selectRef.current = onSelect;
  const select = useCallback((key: CliSessionKey) => selectRef.current(key), []);
  const choose = useCallback((next: TimelineRange) => { tipApi.hide(); setClock(Date.now()); setRange(next); }, [tipApi]);
  const openDay = useCallback((day: string) => choose({ kind: "days", start: day, end: day }), [choose]);
  const toggle = useCallback((key: string) => setExpanded(old => {
    const next = new Set(old);
    if (next.has(key)) next.delete(key); else next.add(key);
    return next;
  }), []);
  const toggleRows = useCallback(() => setExpanded(old => toggleAll(keys, old)), [keys]);
  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.pointerType !== "mouse" || e.button !== 0 || (e.target as Element).closest("button, a, input, [role='button']")) return;
    drag.current = { x: e.clientX, y: e.clientY, left: e.currentTarget.scrollLeft, top: e.currentTarget.scrollTop };
    e.currentTarget.setPointerCapture(e.pointerId);
    setDragging(true);
  };
  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d) return;
    e.currentTarget.scrollLeft = d.left - (e.clientX - d.x);
    e.currentTarget.scrollTop = d.top - (e.clientY - d.y);
  };
  const endDrag = () => { if (drag.current) { drag.current = null; setDragging(false); } };
  const hours = data?.level === "hours";

  return <section className="session-timeline" ref={section} aria-label="会话时间线" aria-busy={!data || stale}
    style={{ "--tl-name-w": nameWidth + "px", "--tl-gap": GAP + "px" } as CSSProperties}>
    <header className="tl-head">
      <button type="button" className="tl-icon tl-back" aria-label="返回会话目录" onClick={onBack}><ArrowLeft size={16} /></button>
      <div className="tl-title"><h2>时间线</h2>{data && !stale && <small>{count} 个会话</small>}</div>
      <div className="tl-tools">
        {hours && scale && count > 0 && <div className="tl-seg" role="group" aria-label="移动时间线">
          <button type="button" aria-label="往前 6 小时" onClick={() => scroller.current?.scrollBy({ left: -6 * HOUR_PX, behavior: "smooth" })}><ChevronLeft size={15} /></button>
          {win.live && <button type="button" onClick={() => { const el = scroller.current; if (el) el.scrollTo({ left: nowLeft(el), behavior: "smooth" }); }}>现在</button>}
          <button type="button" aria-label="往后 6 小时" onClick={() => scroller.current?.scrollBy({ left: 6 * HOUR_PX, behavior: "smooth" })}><ChevronRight size={15} /></button>
        </div>}
        <RangePicker range={range} label={win.label} now={clock} onChange={choose} />
        {data?.summaryModel !== undefined && <button type="button" className="tl-summary-pill" data-on={data.summaryModel ? "1" : "0"} onClick={onModelSettings}
          title={data.summaryModel ? "会话摘要模型：" + data.summaryModel : "在模型设置里选择会话摘要模型"}>
          <Sparkles size={13} aria-hidden /><span>会话摘要</span>{data.summaryModel && <em>{data.summaryModel}</em>}
        </button>}
      </div>
    </header>
    {error && data && <div className="tl-banner" role="alert">{error}<button type="button" onClick={() => setRefresh(n => n + 1)}>重试</button></div>}
    <div ref={scroller} tabIndex={0} aria-label="时间线图表"
      className={"tl-scroll" + (hours ? " is-hours" : " is-days") + (dragging ? " is-dragging" : "") + (stale ? " is-stale" : "")}
      onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={endDrag} onPointerCancel={endDrag}
      onScroll={() => {
        if (tip) tipApi.hide();
        remember();
        if (!frame.current) frame.current = requestAnimationFrame(() => {
          frame.current = 0;
          const left = Math.round((scroller.current?.scrollLeft ?? 0) / 8) * 8;
          setViewLeft(old => old === left ? old : left);
        });
      }}>
      {!data ? <div className={"tl-state" + (error ? " is-error" : "")} role={error ? "alert" : "status"}>
        {error ? <>{error}<button type="button" onClick={() => setRefresh(n => n + 1)}>重试</button></> : "正在读取…"}
      </div>
        : !count ? <div className="tl-state">这段时间没有会话活动</div>
          : data.level === "hours" && scale ? <HoursChart rows={hourRows} scale={scale} now={data.now} today={today} expanded={expanded}
            compact={nameWidth < 216} viewLeft={viewLeft} toggle={toggle} toggleAll={toggleRows} select={select} tip={tipApi} />
            : data.level === "days" ? <DaysChart rows={dayRows} days={data.days} today={today} openDay={openDay} select={select} tip={tipApi} /> : null}
    </div>
    {tip && <div className={"tl-tip" + (tip.below ? " is-below" : "")} style={{ left: tip.x, top: tip.y }} role="tooltip">{tip.text}</div>}
  </section>;
}
