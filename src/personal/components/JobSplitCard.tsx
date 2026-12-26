// One card for a request the Bot split up: every part side by side, its picture as soon as there is one.
import { useLayoutEffect, useRef, useState } from "react";
import { Square } from "lucide-react";
import { userErrorText } from "../../lib/http-errors";
import { busyJob, str, type Job, type JobSplit, type RecordRow } from "../api";
import { partState, partText, splitParts, splitState, useJobSplits, useVisual } from "../job-splits";
import { approvalButton } from "../ui/overlay";
import { AgentAvatar } from "./AgentAvatar";
import { PreviewFrame } from "./HtmlPreview";
import "./bot-collaboration.css";
import "./job-split.css";

/** Parts are drawn for a 360-wide phone; the tile shows the first screen of that, scaled down. */
const PAGE_WIDTH = 360;

export function PartPicture({ part, live = false }: { part: Job; live?: boolean }) {
  const visual = useVisual(part.visualId);
  const box = useRef<HTMLSpanElement>(null);
  const [scale, setScale] = useState(0);
  useLayoutEffect(() => {
    const node = box.current;
    if (!node || live) return;
    const observer = new ResizeObserver(() => setScale(node.clientWidth / PAGE_WIDTH));
    observer.observe(node);
    return () => observer.disconnect();
  }, [live, part.visualId]);
  if (!part.visualId) return null;
  if (live) return visual ? "html" in visual ? <PreviewFrame source={visual.html} label={part.title} fill/> : <img src={`${visual.image}?preview=1`} alt={part.title}/> : <span className="split-loading"/>;
  return <span className="split-picture" ref={box} aria-hidden="true">
    {!visual ? null : "image" in visual ? <img src={`${visual.image}?preview=1&compact=1`} alt="" draggable={false}/>
      : scale ? <span className="split-page" inert style={{ width: PAGE_WIDTH, transform: `scale(${scale})` }}><PreviewFrame source={visual.html} label={part.title} fill/></span> : null}
  </span>;
}

function StopSplit({ split }: { split: JobSplit }) {
  const store = useJobSplits();
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const stop = async () => {
    if (busy) return;
    setBusy(true); setError("");
    try { await store?.stop(split); } catch (failure) { setError(userErrorText(failure, "没有停下来，请再试一次")); } finally { setBusy(false); }
  };
  return <div className="collab-status-row is-stop-only"><div className="collab-stop">
    {error ? <span role="alert">{error}</span> : null}
    <button type="button" {...approvalButton(busy)} onClick={() => void stop()}><Square size={10} fill="currentColor" strokeWidth={0} aria-hidden="true"/>{busy ? "正在停止…" : "停止"}</button>
  </div></div>;
}

export function JobSplitCard({ split, jobs, bot, bots }: { split: JobSplit; jobs: ReadonlyMap<string, Job>; bot?: RecordRow; bots: RecordRow[] }) {
  const store = useJobSplits();
  const parts = splitParts(split, jobs), state = splitState(split, parts);
  return <section className="collab-card split-card" data-tone={state.tone} aria-label={`拆开做：${split.title}`}>
    <div className="split-head"><strong className="collab-title-text">{split.title}</strong><span className="collab-state" role="status">{state.label}</span></div>
    <div className="split-parts" data-count={parts.length}>
      {parts.map((part) => {
        const busy = busyJob(part), note = partState(part), text = partText(part);
        return <button type="button" key={part.id} className="split-part" data-stage={part.stage} aria-pressed={store?.focus?.jobId === part.id}
          aria-label={`${part.title}，${note || (busy ? part.progress || "在做" : "做好了")}，点开看`} onClick={(event) => store?.open(split, part.id, event.currentTarget)}>
          {busy ? <span className="split-face"><AgentAvatar bot={bot} allBots={bots} size={30} state="working" animate showBadge={false}/></span> : null}
          <span className="split-tile" data-busy={busy || undefined}>
            {part.visualId ? <PartPicture part={part}/> : <span className="split-text">{busy ? part.progress || (part.stage === "queued" ? "排队中" : "刚开始") : text || note}</span>}
          </span>
          <span className="split-caption"><span>{part.title}</span>{note ? <em>{note}</em> : null}</span>
        </button>;
      })}
    </div>
    {state.running && !split.stopped ? <StopSplit split={split}/> : null}
  </section>;
}

/** The helper the user kept: it steps out of the Bot's own look into the one it was given. */
export function KeptBotCard({ kept, at, bot, bots, open }: { kept: RecordRow; at: number; bot?: RecordRow; bots: RecordRow[]; open(id: string): void }) {
  // Only the moment itself is animated, not every later visit to the chat.
  const [fresh] = useState(() => Date.now() - at < 10_000);
  return <section className="collab-card kept-card" aria-label={`已留下：${str(kept.name)}`}>
    <span className="kept-faces" data-fresh={fresh || undefined} aria-hidden="true">{fresh ? <AgentAvatar bot={bot} allBots={bots} size={72} showBadge={false}/> : null}<AgentAvatar bot={kept} allBots={bots} size={72} showBadge={false}/></span>
    <span className="kept-copy"><strong>{str(kept.name)}</strong><span>留下了，以后这类事直接找它</span></span>
    <button type="button" onClick={() => open(str(kept.id))}>去找它</button>
  </section>;
}
