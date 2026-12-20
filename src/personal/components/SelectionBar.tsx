// NexBot's copy/quote bar belongs to a single message, never the surrounding
// transcript (author, time, document outline, attachments or message actions).
import { useEffect, useRef, useState, type RefObject } from "react";
import { createPortal } from "react-dom";
import { Check, Copy, Quote } from "lucide-react";
import { useCopyFeedback } from "../../lib/copy-text";

interface Picked { text: string; messageId: string; left: number; top: number }

function readSelection(host: HTMLElement): Picked | undefined {
  const selection = document.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount !== 1) return;
  const range = selection.getRangeAt(0);
  const node = range.commonAncestorContainer;
  const element = node instanceof Element ? node : node.parentElement;
  const body = element?.closest(".bubble .markdown, .doc-body .markdown");
  const message = body?.closest<HTMLElement>(".message[data-message-id]");
  if (!message?.dataset.messageId || !host.contains(message)) return;
  // The browser's rendered text preserves line breaks between Markdown blocks.
  const text = selection.toString() || range.toString();
  if (!text.trim()) return;
  const rect = range.getBoundingClientRect();
  const below = rect.bottom + 52 < window.innerHeight;
  return {
    text, messageId: message.dataset.messageId,
    left: Math.max(12, Math.min(rect.left, window.innerWidth - 200)),
    top: below ? rect.bottom + 8 : Math.max(8, rect.top - 48),
  };
}

function CopySelection({ text }: { text: string }) {
  const { state, copy } = useCopyFeedback(text);
  return <button type="button" onClick={copy}>
    {state === "copied" ? <Check size={14} aria-hidden="true"/> : <Copy size={14} aria-hidden="true"/>}
    {state === "copied" ? "已复制" : state === "failed" ? "复制失败" : "复制"}
  </button>;
}

export function SelectionBar({ root, onQuote }: {
  root: RefObject<HTMLElement | null>;
  onQuote(text: string, messageId: string): void;
}) {
  const [picked, setPicked] = useState<Picked>();
  const bar = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const host = root.current;
    if (!host) return;
    let frame = 0, dragging = false;
    const dismiss = () => { cancelAnimationFrame(frame); setPicked(undefined); };
    const read = () => {
      if (dragging) return;
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => setPicked(readSelection(host)));
    };
    const down = (event: PointerEvent) => {
      if (!(event.target instanceof Node) || bar.current?.contains(event.target)) return;
      dismiss();
      // Touch selection handles and keyboard selection can change the range
      // without a corresponding pointerup in the transcript.
      dragging = event.button === 0 && event.pointerType !== "touch" && host.contains(event.target);
    };
    const finish = () => {
      if (!dragging) return;
      dragging = false;
      read();
    };
    const contextMenu = (event: MouseEvent) => {
      if (!(event.target instanceof Element)) return;
      const message = event.target.closest(".markdown")?.closest<HTMLElement>(".message[data-message-id]");
      if (!message) return;
      const current = readSelection(host);
      if (!current || message.dataset.messageId !== current.messageId) return;
      event.preventDefault();
      setPicked(current);
    };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") dismiss(); };
    document.addEventListener("pointerdown", down, true);
    window.addEventListener("pointerup", finish, true);
    window.addEventListener("pointercancel", finish, true);
    document.addEventListener("selectionchange", read);
    document.addEventListener("keydown", escape);
    host.addEventListener("contextmenu", contextMenu);
    host.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("pointerdown", down, true);
      window.removeEventListener("pointerup", finish, true);
      window.removeEventListener("pointercancel", finish, true);
      document.removeEventListener("selectionchange", read);
      document.removeEventListener("keydown", escape);
      host.removeEventListener("contextmenu", contextMenu);
      host.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
    };
  }, [root]);

  if (!picked) return null;
  const stage = root.current?.closest(".workspace-stage") ?? document.body;
  return createPortal(
    <div ref={bar} className="selection-bar" role="toolbar" aria-label="选中文字" style={{ left: picked.left, top: picked.top }}
      onPointerDown={event => event.preventDefault()}>
      <CopySelection key={picked.text} text={picked.text}/>
      <button type="button" onClick={() => { document.getSelection()?.removeAllRanges(); setPicked(undefined); onQuote(picked.text, picked.messageId); }}>
        <Quote size={14} aria-hidden="true"/>引用
      </button>
    </div>,
    stage,
  );
}
