// Selected words in a NexBot message get a small bar right under them (docs/plans/2026-12-16-tone-ui-redesign.md
// §11, after beautifului.dev's Selection Actions): copy them, or quote just them in the reply. Mouse and pen
// only; touch keeps the system's own selection menu. Styles in ../tool-steps.css (.selection-bar).
import { useEffect, useRef, useState, type RefObject } from "react";
import { createPortal } from "react-dom";
import { Check, Copy, Quote } from "lucide-react";

interface Picked { text: string; messageId: string; left: number; top: number }

export function SelectionBar({ root, onQuote }: {
  /** the transcript; a selection must start and end inside one message bubble in it */
  root: RefObject<HTMLElement | null>;
  onQuote(text: string, messageId: string): void;
}) {
  const [picked, setPicked] = useState<Picked>();
  const [copied, setCopied] = useState(false);
  const bar = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const host = root.current;
    if (!host) return;
    let frame = 0;
    const read = (event: PointerEvent) => {
      if (event.pointerType === "touch") return;
      cancelAnimationFrame(frame);
      // after the browser settles the selection of this gesture
      frame = requestAnimationFrame(() => {
        const selection = document.getSelection();
        if (!selection || selection.isCollapsed || !selection.rangeCount) return;
        const range = selection.getRangeAt(0);
        const text = (range.toString() || selection.toString()).trim();
        if (!text) return;
        const element = (node: Node) => node instanceof Element ? node : node.parentElement;
        const start = element(range.startContainer)?.closest(".message .bubble"), end = element(range.endContainer)?.closest(".message .bubble");
        const message = start?.closest<HTMLElement>("[data-message-id]");
        if (!start || start !== end || !message || !host.contains(message)) return;
        const rects = range.getClientRects(), last = rects[rects.length - 1] ?? range.getBoundingClientRect();
        const below = last.bottom + 8 + 44 < window.innerHeight;
        setCopied(false);
        setPicked({ text, messageId: message.dataset.messageId ?? "", left: last.left, top: below ? last.bottom + 8 : last.top - 48 });
      });
    };
    const changed = () => { const selection = document.getSelection(); if (!selection || selection.isCollapsed) setPicked(undefined); };
    const away = (event: Event) => { if (!(event.target instanceof Node && bar.current?.contains(event.target))) setPicked(undefined); };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") setPicked(undefined); };
    host.addEventListener("pointerup", read);
    document.addEventListener("selectionchange", changed);
    document.addEventListener("keydown", escape);
    host.addEventListener("scroll", away, true);
    window.addEventListener("resize", away);
    return () => {
      cancelAnimationFrame(frame);
      host.removeEventListener("pointerup", read);
      document.removeEventListener("selectionchange", changed);
      document.removeEventListener("keydown", escape);
      host.removeEventListener("scroll", away, true);
      window.removeEventListener("resize", away);
    };
  }, [root]);

  if (!picked) return null;
  const stage = root.current?.closest(".workspace-stage") ?? document.body;
  const left = Math.max(12, Math.min(picked.left, window.innerWidth - 200));
  return createPortal(
    <div ref={bar} className="selection-bar" role="toolbar" aria-label="选中文字" style={{ left, top: picked.top }}
      onPointerDown={event => event.preventDefault()}>
      <button type="button" onClick={() => void navigator.clipboard?.writeText(picked.text).then(() => setCopied(true))}>
        {copied ? <Check size={14} aria-hidden="true"/> : <Copy size={14} aria-hidden="true"/>}{copied ? "已复制" : "复制"}
      </button>
      <button type="button" onClick={() => { onQuote(picked.text, picked.messageId); document.getSelection()?.removeAllRanges(); setPicked(undefined); }}>
        <Quote size={14} aria-hidden="true"/>引用
      </button>
    </div>,
    stage,
  );
}
