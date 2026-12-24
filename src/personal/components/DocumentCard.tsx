import { useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronDown } from "lucide-react";
import { DOCUMENT_LINES, replyLayout } from "../long-reply";

const CLAMP_ENTER = 218, CLAMP_EXIT = 204, HEADINGS = "h1,h2,h3,h4";

function extractOutlineFromMarkdown(markdown: string): string[] {
  const headings: string[] = [];
  let fence: string | undefined;
  for (const raw of markdown.replace(/\r\n?/g, "\n").split("\n")) {
    if (fence) {
      if (new RegExp(`^ {0,3}${fence[0]}{${fence.length},}[ \\t]*$`).test(raw)) fence = undefined;
      continue;
    }
    const open = /^ {0,3}(`{3,}|~{3,})/.exec(raw);
    if (open) { fence = open[1]; continue; }
    const h = /^ {0,3}#{1,4}[ \t]+(.+?)[ \t]*#*$/.exec(raw);
    if (h) {
      const cleaned = h[1]!
        .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
        .replace(/[*_`~]/g, "")
        .trim();
      if (cleaned) headings.push(cleaned);
    }
  }
  return headings;
}

/** A long reply: outline chips from its own headings, a clamped body and a toggle.
 * When `markdown` is supplied, initial clamp state and outline chips are derived synchronously
 * on the first render to avoid a two-pass 2000px -> 230px layout collapse jump. */
export function DocumentCard({ children, markdown, onExpand }: { children: ReactNode; markdown?: string; onExpand?: () => void }) {
  const root = useRef<HTMLDivElement>(null), body = useRef<HTMLDivElement>(null), content = useRef<HTMLDivElement>(null), bodyId = useId();
  const initialEstimate = useMemo(() => {
    if (!markdown) return { tall: false, outline: [] as string[] };
    const layout = replyLayout(markdown);
    return {
      tall: layout.lines >= Math.max(8, DOCUMENT_LINES - 2),
      outline: layout.headings ? extractOutlineFromMarkdown(markdown) : [],
    };
  }, [markdown]);
  const [open, setOpen] = useState(false);
  const [tall, setTall] = useState(initialEstimate.tall);
  const [outline, setOutline] = useState<string[]>(initialEstimate.outline);
  useLayoutEffect(() => {
    const el = content.current;
    if (!el) return;
    // Observe the unclamped inner wrapper so toggling data-tall / data-clamped on .doc-body
    // never feeds back into ResizeObserver, and apply hysteresis around the clamp threshold.
    const measure = () => {
      const height = el.scrollHeight;
      setTall((prev) => {
        const next = prev ? height >= CLAMP_EXIT : height > CLAMP_ENTER;
        return prev === next ? prev : next;
      });
      const next = [...el.querySelectorAll(HEADINGS)].map((heading) => (heading.textContent ?? "").trim());
      setOutline((current) => current.length === next.length && current.every((title, index) => title === next[index]) ? current : next);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  const expand = () => { onExpand?.(); setOpen(true); };
  const jump = (index: number) => { expand(); requestAnimationFrame(() => body.current?.querySelectorAll(HEADINGS)[index]?.scrollIntoView({ behavior: "smooth", block: "center" })); };
  const toggle = () => { if (open) { setOpen(false); requestAnimationFrame(() => root.current?.scrollIntoView({ block: "nearest" })); } else expand(); };
  return <div className="doc" ref={root} data-open={open || undefined} data-tall={tall || undefined} data-clamped={(tall && !open) || undefined}>
    {outline.some(Boolean) ? <nav className="doc-outline" aria-label="大纲">{outline.map((title, index) => title ? <button type="button" key={index} onClick={() => jump(index)}>{title}</button> : null)}</nav> : null}
    <div className="doc-body" id={bodyId} ref={body}><div className="doc-content" ref={content}>{children}</div></div>
    {tall ? <button type="button" className="doc-more" aria-expanded={open} aria-controls={bodyId} onClick={toggle}><span>{open ? "收起" : "展开全文"}</span><ChevronDown size={13}/></button> : null}
  </div>;
}
