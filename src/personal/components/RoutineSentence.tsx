import { userErrorText } from "../../lib/http-errors";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { AlarmClock, Check } from "lucide-react";
import { parseRoutineSentence, TASK_KIND_LABEL, type RoutineSchedule, type RoutineTaskKind } from "../routine-sentence";

export interface RoutineDraft {
  name: string; prompt: string; scheduleKind: RoutineSchedule["kind"]; timeZone: string;
  localTime?: string; intervalMinutes?: number; runAt?: number; taskKind?: RoutineTaskKind;
}

/** 定时任务 written as one sentence (docs/plans/2026-12-16-tone-ui-redesign.md §11.10). The time is marked
 * where it was written and shown as a tag with the kind of task; Enter or 建立 saves it. */
export function RoutineSentence({ onSave, onDone }: { onSave(draft: RoutineDraft): Promise<void>; onDone(): void }) {
  const [text, setText] = useState("");
  const [now] = useState(() => Date.now());
  const parsed = useMemo(() => parseRoutineSentence(text, now), [text, now]);
  const [pending, setPending] = useState(false), [error, setError] = useState(""), [saved, setSaved] = useState("");
  const input = useRef<HTMLInputElement>(null), mirror = useRef<HTMLDivElement>(null);
  // The marked copy behind the field scrolls with it.
  useLayoutEffect(() => { if (mirror.current && input.current) mirror.current.scrollLeft = input.current.scrollLeft; });
  const ready = Boolean(parsed.schedule && parsed.action && !parsed.problem);
  const save = async () => {
    if (!ready || pending) return;
    // A time counted from now is counted from saving.
    const fresh = parseRoutineSentence(text, Date.now()), schedule = fresh.schedule;
    if (!schedule || fresh.problem) { setError(fresh.problem ?? ""); return; }
    setPending(true); setError("");
    try {
      await onSave({
        name: fresh.action.slice(0, 40), prompt: fresh.action, scheduleKind: schedule.kind, timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
        ...(schedule.kind === "daily" ? { localTime: schedule.localTime } : schedule.kind === "interval" ? { intervalMinutes: schedule.intervalMinutes } : { runAt: schedule.runAt }),
        ...(fresh.taskKind ? { taskKind: fresh.taskKind } : {}),
      });
      setSaved(schedule.label);
      window.setTimeout(onDone, 1400);
    } catch (failure) { setError(userErrorText(failure, "没能建立定时任务")); }
    finally { setPending(false); }
  };
  if (saved) return <div className="routine-sentence is-saved" role="status"><Check size={16} aria-hidden="true"/><span>已建立</span><small>{saved} · {parsed.action}</small></div>;
  const [start, end] = parsed.span ?? [text.length, text.length];
  const note = error || (text.trim() ? parsed.problem : "");
  return <div className="routine-sentence">
    <div className="routine-sentence-field">
      <div ref={mirror} className="routine-sentence-mirror" aria-hidden="true">{text.slice(0, start)}{parsed.span ? <mark>{text.slice(start, end)}</mark> : null}{text.slice(end)}</div>
      <input ref={input} value={text} maxLength={300} aria-label="用一句话写定时任务" aria-describedby="routine-sentence-note" placeholder="每天 9:00 整理昨天的待办" readOnly={pending}
        onChange={(event) => { setText(event.target.value); setError(""); }}
        onScroll={(event) => { if (mirror.current) mirror.current.scrollLeft = event.currentTarget.scrollLeft; }}
        onKeyDown={(event) => { if (event.key === "Enter" && !event.nativeEvent.isComposing && event.keyCode !== 229) { event.preventDefault(); void save(); } }}/>
    </div>
    {parsed.schedule || parsed.taskKind ? <div className="routine-sentence-tags">
      {parsed.schedule ? <span className="routine-tag is-time"><AlarmClock size={13} aria-hidden="true"/>{parsed.schedule.label}</span> : null}
      {parsed.taskKind ? <span className="routine-tag">{TASK_KIND_LABEL[parsed.taskKind]}</span> : null}
      {parsed.action && parsed.schedule ? <span className="routine-sentence-action">{parsed.action}</span> : null}
    </div> : null}
    <div className="routine-sentence-foot">
      <p id="routine-sentence-note" className={error ? "is-error" : undefined} aria-live="polite">{note}</p>
      <button type="button" className="primary" disabled={!ready} aria-disabled={pending || undefined} onClick={() => void save()}>{pending ? "建立中…" : "建立"}</button>
    </div>
  </div>;
}
