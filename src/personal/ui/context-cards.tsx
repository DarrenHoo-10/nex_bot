// Context cards (docs/plans/2026-12-16-tone-ui-redesign.md §9.6, after beautifului.dev): retrieved
// pieces of material, each with its title, size, an excerpt and where it came from. Cards rise in
// one after another; the source chips follow a beat later. Used under NexBot replies and in the
// knowledge library's sources panel. Styles in ../context-cards.css.
import { useEffect, useState, type ReactNode, type Ref } from "react";
import { ArrowUpRight } from "lucide-react";
import { cn } from "./cn";

export type ContextTone = "ink" | "amber" | "blue" | "green" | "red" | "violet" | "teal" | "gray";

export interface ContextCardItem {
  key: string;
  title: ReactNode;
  /** characters of the whole piece; shown as "N 字" */
  chars?: number;
  /** `[n]` before the title, for numbered citations */
  number?: number;
  body: ReactNode;
  /** the little square on the chip: one or a few characters */
  badge: string;
  tone: ContextTone;
  source: string;
  /** secondary text after the chip, e.g. a date */
  meta?: ReactNode;
  /** the chip opens the source in place */
  onOpen?(): void;
  /** the chip is a link to elsewhere */
  href?: string;
  picked?: boolean;
  ref?: Ref<HTMLElement>;
  className?: string;
}

const count = new Intl.NumberFormat("zh-CN");

function Chip({ item, shown, index }: { item: ContextCardItem; shown: boolean; index: number }) {
  const inner = <>
    <span className="ctx-badge" data-tone={item.tone} aria-hidden="true">{item.badge}</span>
    <span className="ctx-source">{item.source}</span>
    {item.onOpen || item.href ? <ArrowUpRight size={11} strokeWidth={2.4} aria-hidden="true"/> : null}
  </>;
  const props = { className: "ctx-chip", "data-shown": shown ? "" : undefined, style: { transitionDelay: `${index * 80}ms` } };
  if (item.href) return <a {...props} href={item.href} target="_blank" rel="noreferrer" title={item.href}>{inner}</a>;
  if (item.onOpen) return <button {...props} type="button" onClick={item.onOpen}>{inner}</button>;
  return <span {...props}>{inner}</span>;
}

export function ContextCards({ header, total, items, more, className }: {
  header?: ReactNode;
  /** shown beside the header; defaults to the number of cards */
  total?: number;
  items: readonly ContextCardItem[];
  /** a quiet line after the cards, e.g. how many more were found */
  more?: ReactNode;
  className?: string;
}) {
  const [shown, setShown] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setShown(true), 700);
    return () => clearTimeout(timer);
  }, []);
  return (
    <div className={cn("ctx-cards", className)}>
      {header ? <div className="ctx-head"><span>{header}</span><span className="ctx-count">{count.format(total ?? items.length)}</span></div> : null}
      {items.map((item, index) => (
        <section key={item.key} ref={item.ref} className={cn("ctx-card", item.className)} data-picked={item.picked ? "" : undefined} style={{ animationDelay: `${index * 100}ms` }}>
          <div className="ctx-bar">
            <svg className="ctx-lines" width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" aria-hidden="true"><path d="M4 6h16M4 12h16M4 18h10"/></svg>
            {item.number ? <b className="ctx-num">[{item.number}]</b> : null}
            <span className="ctx-title">{item.title}</span>
            {item.chars ? <span className="ctx-chars">{count.format(item.chars)} 字</span> : null}
          </div>
          <div className="ctx-body">{item.body}</div>
          <div className="ctx-foot">
            <Chip item={item} shown={shown} index={index}/>
            {item.meta ? <span className="ctx-meta">{item.meta}</span> : null}
          </div>
        </section>
      ))}
      {more ? <p className="ctx-more">{more}</p> : null}
    </div>
  );
}
