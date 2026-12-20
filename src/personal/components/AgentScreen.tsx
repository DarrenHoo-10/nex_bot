import { useEffect, useRef, useState } from "react";
import { LoaderCircle, Maximize2, Smartphone } from "lucide-react";
import { api, type PreviewItem, type ToolStep } from "../api";
import { ImageLightbox } from "./ImageLightbox";

/** The latest screen a device.computer / device.phone step returned, framed in the reply
 * (docs/plans/2026-12-16-tone-ui-redesign.md §11.8). A computer's screen loads when the card comes into
 * view and follows newer steps while the task runs; a phone's loads only when asked for, as its step detail
 * always has. A screen that is no longer kept is not shown at all. Click for full size. */
export function AgentScreen({ step, live }: { step: ToolStep; live: boolean }) {
  const phone = step.tool_name === "device.phone", label = phone ? "手机画面" : "电脑画面";
  const frame = useRef<HTMLButtonElement>(null);
  const [visible, setVisible] = useState(() => typeof IntersectionObserver === "undefined");
  const [asked, setAsked] = useState(!phone);
  const [shot, setShot] = useState<{ id: string; src: string; summary: string }>();
  const [missing, setMissing] = useState("");
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const element = frame.current;
    if (visible || !element) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) { setVisible(true); observer.disconnect(); }
    }, { rootMargin: "240px 0px" });
    observer.observe(element);
    return () => observer.disconnect();
  }, [visible]);
  useEffect(() => {
    if (!visible || !asked || shot?.id === step.id || missing === step.id) return;
    let current = true;
    api<PreviewItem>(`preview?callId=${encodeURIComponent(step.id)}`).then((item) => {
      const image = item.images?.find((candidate) => candidate.mimeType && candidate.data);
      if (!current) return;
      if (image) setShot({ id: step.id, src: `data:${image.mimeType};base64,${image.data}`, summary: step.summary });
      else setMissing(step.id);
    }).catch(() => { if (current) setMissing(step.id); });
    return () => { current = false; };
  }, [visible, asked, step.id, step.summary, shot?.id, missing]);
  // A newer step's screen replaces the shown one only once it has loaded; with none kept, there is no card.
  if (!shot && missing === step.id) return null;
  const waiting = !phone || asked;
  return <figure className="agent-screen" data-kind={phone ? "phone" : "computer"} data-loaded={shot ? "" : undefined}>
    <button ref={frame} type="button" className="agent-screen-frame" disabled={!shot && waiting}
      aria-label={shot ? `放大${label}` : waiting ? `${label}加载中` : `查看${label}`}
      onClick={() => shot ? setOpen(true) : setAsked(true)}>
      {shot ? <img key={shot.id} src={shot.src} alt={shot.summary ? `${label}：${shot.summary}` : label} draggable={false}/>
        : <span className="agent-screen-empty">{waiting ? <LoaderCircle className="step-spin" size={16} aria-hidden="true"/> : <><Smartphone size={16} aria-hidden="true"/>查看{label}</>}</span>}
      {shot ? <span className="agent-screen-open" aria-hidden="true"><Maximize2 size={13}/>放大</span> : null}
    </button>
    <figcaption>
      {live ? <i className="agent-screen-live" title="正在操作"/> : null}
      <span>{label}</span>
      {(shot?.summary ?? step.summary) ? <span className="agent-screen-step">{shot?.summary ?? step.summary}</span> : null}
    </figcaption>
    {open && shot ? <ImageLightbox src={shot.src} alt={shot.summary ? `${label}：${shot.summary}` : label} onClose={() => setOpen(false)}/> : null}
  </figure>;
}
