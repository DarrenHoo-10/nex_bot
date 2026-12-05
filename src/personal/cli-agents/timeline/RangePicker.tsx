import { CalendarDays, ChevronDown, ChevronLeft, ChevronRight } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { shanghaiDate } from "../../../../shared/cli-timeline";
import { MAX_DAYS, addDays, daysBetween, md, monthGrid, shiftMonth, type TimelineRange } from "./timeline-model";

/** Presets, or any span of up to seven days picked on a calendar. One day is shown by the hour. */
export function RangePicker({ range, label, now, onChange }: { range: TimelineRange; label: string; now: number; onChange(next: TimelineRange): void }) {
  const today = shanghaiDate(now);
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState<{ start: string; end: string; done: boolean } | null>(null);
  const [month, setMonth] = useState(today.slice(0, 7) + "-01");
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => { if (!box.current?.contains(e.target as Node)) setOpen(false); };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
    document.addEventListener("pointerdown", away);
    document.addEventListener("keydown", key);
    return () => { document.removeEventListener("pointerdown", away); document.removeEventListener("keydown", key); };
  }, [open]);
  const presets: [string, TimelineRange][] = [
    ["最近 24 小时", { kind: "last24" }],
    ["今天", { kind: "days", start: today, end: today }],
    ["昨天", { kind: "days", start: addDays(today, -1), end: addDays(today, -1) }],
    ["最近 3 天", { kind: "days", start: addDays(today, -2), end: today }],
    ["最近 7 天", { kind: "days", start: addDays(today, -6), end: today }],
  ];
  const same = (r: TimelineRange) => JSON.stringify(r) === JSON.stringify(range);
  const choose = (r: TimelineRange) => { setOpen(false); onChange(r); };
  const toggle = () => {
    setDraft(range.kind === "days" ? { start: range.start, end: range.end, done: true } : null);
    setMonth((range.kind === "days" ? range.end : today).slice(0, 7) + "-01");
    setOpen(o => !o);
  };
  // The first click sets the start; a second within seven days closes the range; anything else starts over.
  const pick = (d: string) => {
    if (!draft || draft.done || Math.abs(daysBetween(draft.start, d)) >= MAX_DAYS) { setDraft({ start: d, end: d, done: false }); return; }
    setDraft({ start: d < draft.start ? d : draft.start, end: d < draft.start ? draft.start : d, done: true });
  };
  const blocked = (d: string) => d > today || (!!draft && !draft.done && Math.abs(daysBetween(draft.start, d)) >= MAX_DAYS);
  const span = draft ? daysBetween(draft.start, draft.end) + 1 : 0;
  return <div className="tl-range" ref={box}>
    <button type="button" className="tl-range-btn" aria-haspopup="dialog" aria-expanded={open} onClick={toggle}>
      <CalendarDays size={14} aria-hidden /><span>{label}</span><ChevronDown size={13} aria-hidden />
    </button>
    {open && <div className="tl-pop" role="dialog" aria-label="选择时间范围">
      <div className="tl-presets">
        {presets.map(([text, r]) => <button type="button" key={text} className={same(r) ? "is-on" : undefined} onClick={() => choose(r)}>{text}</button>)}
      </div>
      <div className="tl-cal-head">
        <button type="button" className="tl-icon" aria-label="上个月" onClick={() => setMonth(m => shiftMonth(m, -1))}><ChevronLeft size={15} /></button>
        <strong>{Number(month.slice(0, 4))}年{Number(month.slice(5, 7))}月</strong>
        <button type="button" className="tl-icon" aria-label="下个月" disabled={month >= today.slice(0, 7) + "-01"} onClick={() => setMonth(m => shiftMonth(m, 1))}><ChevronRight size={15} /></button>
      </div>
      <div className="tl-cal">
        {"一二三四五六日".split("").map(w => <span key={w} className="tl-cal-w">{w}</span>)}
        {monthGrid(month).map(d => {
          const inside = !!draft && d >= draft.start && d <= draft.end;
          const edge = !!draft && (d === draft.start || d === draft.end);
          return <button type="button" key={d} aria-label={md(d)} aria-pressed={edge || undefined} disabled={blocked(d)} onClick={() => pick(d)}
            className={["tl-cal-d", d.slice(0, 7) !== month.slice(0, 7) && "is-out", d === today && "is-today", inside && "is-in", edge && "is-edge"].filter(Boolean).join(" ")}>
            {Number(d.slice(8, 10))}
          </button>;
        })}
      </div>
      <div className="tl-range-foot">
        <span>{draft ? (span === 1 ? `${md(draft.start)}，按小时看` : `${md(draft.start)} – ${md(draft.end)}，按天看`) : "选择开始日期"}</span>
        <small>最长 7 天</small>
        <button type="button" className="tl-apply" disabled={!draft} onClick={() => draft && choose({ kind: "days", start: draft.start, end: draft.end })}>应用</button>
      </div>
    </div>}
  </div>;
}
