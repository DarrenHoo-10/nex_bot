// One part of a split request, large: right panel on desktop, bottom sheet on a phone. Its page can be used here.
import { useEffect, useLayoutEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { ListTree, X } from "lucide-react";
import { busyJob, str, type Job, type JobSplit, type RecordRow } from "../api";
import { RichText } from "../AgentDesktop";
import { addBackStep } from "../android-back";
import { useSheetSwipeDown } from "../cli-agents/RequestCard";
import { usePhoneWidth } from "../cli-agents/use-phone-width";
import { partState, partText, splitParts } from "../job-splits";
import { useModalFocus } from "../ui/modal-layer";
import type { JobCardActions } from "./JobReportCard";
import { PartPicture } from "./JobSplitCard";

export function JobSplitPanel({ split, jobs, jobId, opener, select, actions, ask, keep, close, bots, openBot }: {
  split: JobSplit; jobs: ReadonlyMap<string, Job>; jobId: string; opener?: HTMLElement | null;
  select(jobId: string): void; actions: JobCardActions; ask(part: Job): void; keep(part: Job): void; close(): void;
  bots: readonly RecordRow[]; openBot(id: string): void;
}) {
  const phone = usePhoneWidth();
  const parts = splitParts(split, jobs), part = parts.find((entry) => entry.id === jobId) ?? parts[0];
  const root = useRef<HTMLElement>(null), returnTo = useRef(opener);
  if (opener) returnTo.current = opener;
  const swipe = useSheetSwipeDown(phone ? close : undefined);
  useModalFocus(phone, root);
  useLayoutEffect(() => () => {
    const active = document.activeElement;
    if (active && active !== document.body && !active.closest(".collab-panel, .collab-sheet")) return;
    window.requestAnimationFrame(() => { if (document.activeElement === document.body) returnTo.current?.focus({ preventScroll: true }); });
  }, []);
  useEffect(() => phone ? addBackStep(() => { close(); return true; }) : undefined, [phone, close]);
  useEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing || event.defaultPrevented) return;
      const target = event.target as HTMLElement | null;
      if (!phone && target?.closest?.("input, textarea")) return;
      event.preventDefault();
      close();
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [close, phone]);
  if (!part) return null;
  const busy = busyJob(part), text = partText(part), note = partState(part), kept = bots.find((entry) => part.keptBotId && entry.id === part.keptBotId);
  const finished = part.stage === "done" || part.stage === "review";
  const step = (by: number) => {
    const next = parts[(parts.indexOf(part) + by + parts.length) % parts.length];
    select(next.id);
    window.requestAnimationFrame(() => document.getElementById(`split-tab-${next.id}`)?.focus());
  };
  const tabs = <div className="collab-panel-tabs">
    <div role="tablist" aria-label={split.title} onKeyDown={(event) => { if (event.key === "ArrowRight") step(1); if (event.key === "ArrowLeft") step(-1); }}>
      {parts.map((entry) => <button type="button" role="tab" key={entry.id} id={`split-tab-${entry.id}`} className="split-tab" aria-selected={entry === part} aria-controls="split-stage" tabIndex={entry === part ? 0 : -1} onClick={() => select(entry.id)}>{entry.title}</button>)}
    </div>
    <button type="button" className="icon-button" aria-label="看它是怎么做的" title="看它是怎么做的" onClick={() => { close(); actions.open(part.id); }}><ListTree size={16}/></button>
    <button type="button" className="icon-button" aria-label="关闭" title="关闭（Esc）" onClick={close}><X size={17}/></button>
  </div>;
  const body = <>
    <div className="split-stage" id="split-stage" role="tabpanel" aria-labelledby={`split-tab-${part.id}`} data-picture={part.visualId ? "" : undefined}>
      {part.visualId ? <div className="split-canvas" key={part.visualId}><PartPicture part={part} live/></div> : null}
      {busy ? <p className="collab-live"><span className="processing-dots" aria-hidden="true"><span/><span/><span/></span>{part.progress || (part.stage === "queued" ? "排队中，前面的做完就开始" : "刚开始")}</p>
        : text ? <div className="split-words" data-tone={part.stage === "failed" || part.stage === "blocked" ? "fail" : undefined}><RichText value={text}/></div>
          : <p className="collab-quiet">{note || "没有写结论"}</p>}
    </div>
    {busy ? null : <div className="split-actions">
      {part.stage === "question" ? <button type="button" data-primary onClick={() => { if (phone) close(); actions.reply(part); }}>回答它</button>
        : part.stage === "failed" ? <button type="button" data-primary onClick={() => actions.retry(part)}>再试一次</button>
          : <button type="button" onClick={() => ask(part)}>说说这份</button>}
      {!finished ? null : kept ? <button type="button" onClick={() => openBot(str(kept.id))}>去找「{str(kept.name)}」</button> : <button type="button" onClick={() => keep(part)}>留下它</button>}
    </div>}
  </>;
  if (!phone) return <>{tabs}{body}</>;
  return createPortal(<div className="collab-sheet-overlay" onClick={(event) => { if (event.target === event.currentTarget) close(); }}>
    <section ref={root} tabIndex={-1} role="dialog" aria-modal="true" aria-label={`拆开做：${split.title}`} className="collab-sheet split-sheet" style={swipe.sheetStyle}>
      <div className="collab-sheet-drag" {...swipe.dragHandlers}><span className="collab-sheet-grabber" aria-hidden="true"/>{tabs}</div>
      {body}
    </section>
  </div>, document.body);
}
