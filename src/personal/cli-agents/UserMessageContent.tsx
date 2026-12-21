import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { FileText, MessageSquareText, Quote } from "lucide-react";
import { isPlainUserMessageParts, parseSentAnnotations, parseUserMessageParts, splitCliPastes, stripLeadingMemoryContext, unwrapPastedContent, type CliPasteRange, type CliSentAnnotation } from "../../../shared/cli-agents";
import { parseFileRef } from "../../../shared/cli-files";
import { MessageImages } from "../components/MessageImages";
import { parseMessageMedia, type MessageImage } from "../message-media";
import { CopyMessage, EditMessageButton } from "./SentMessageActions";
import { FILE_ATTACHMENT_BLOCK } from "./composer-additions";
import { FileRefInline, useSessionFileOpener } from "./file-open";

const NO_LOCAL_IMAGES: readonly MessageImage[] = [];

function UserQuoteCard({ text }: { text: string }) {
  const long = text.length > 120 || text.split("\n").length > 3;
  const [expanded, setExpanded] = useState(false);
  const toggle = () => {
    if (!long) return;
    if (window.getSelection?.()?.toString()) return;
    setExpanded((value) => !value);
  };
  return (
    <blockquote
      className="na-user-quote"
      data-collapsible={long ? "1" : undefined}
      data-expanded={expanded ? "1" : undefined}
      title={long ? (expanded ? "点击收起引用" : "点击展开完整引用") : undefined}
      onClick={toggle}
    >
      <span className="na-user-quote-body">{text}</span>
    </blockquote>
  );
}

export function SentDetailsPill({ annotations, pastes, onEdit }: {
  annotations: readonly CliSentAnnotation[]; pastes?: never; onEdit?: never;
} | {
  pastes: string[]; annotations?: never; onEdit?(): void;
}) {
  const [open, setOpen] = useState(false);
  const [placement, setPlacement] = useState<"top" | "bottom">("top");
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const outside = (event: Event) => {
      const target = event.target as Node;
      const wrap = wrapRef.current;
      if (wrap?.querySelector(".na-sent-notes-pill")?.contains(target) || wrap?.querySelector(".na-sent-notes-popover")?.contains(target)) return;
      setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("click", outside, true);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("click", outside, true);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  const toggle = () => {
    if (open) {
      setOpen(false);
      return;
    }
    const el = wrapRef.current;
    if (el) {
      const rect = el.getBoundingClientRect();
      const scrollHost = el.closest(".cli-transcript, .transcript");
      const topLimit = scrollHost ? scrollHost.getBoundingClientRect().top : 0;
      setPlacement(rect.top - topLimit < 220 ? "bottom" : "top");
    }
    setOpen(true);
  };

  return (
    <div ref={wrapRef} className="na-sent-annotations" data-open={open ? "1" : undefined}>
      {open ? (
        <div
          className="na-sent-notes-popover"
          data-placement={placement}
          role="dialog"
          aria-label={pastes ? "已发送粘贴文本" : "已发送注释"}
        >
          <div className="na-notes-list is-readonly" role="list">
            {pastes ? pastes.map((paste, index) => (
              <div key={index} className="na-note-row" role="listitem">
                <span className="na-note-index">{index + 1}.</span>
                <div className="na-note-content">
                  <div className="na-note-comment">{paste}</div>
                  <div className="na-sent-actions">
                    <CopyMessage text={paste}/>
                    {index === 0 && onEdit && <EditMessageButton onEdit={onEdit}/>}
                  </div>
                </div>
              </div>
            )) : annotations.map((ann, index) => (
              <div key={`${index}-${ann.quote.slice(0, 24)}`} className="na-note-row" role="listitem">
                <span className="na-note-index">{index + 1}.</span>
                <div className="na-note-content">
                  <div className="na-note-label">所选文本:</div>
                  <div className="na-note-quote">{ann.quote}</div>
                  <div className="na-note-label is-comment">用户评论:</div>
                  <div className="na-note-comment">{ann.body}</div>
                </div>
              </div>
            ))}
          </div>
        </div>
      ) : null}
      <button
        type="button"
        className="na-sent-notes-pill"
        aria-expanded={open}
        onClick={toggle}
      >
        {pastes ? <FileText size={14} aria-hidden="true"/> : <MessageSquareText size={14} aria-hidden="true"/>}
        {pastes ? <span>{pastes.length} 段粘贴文本</span> : <span>{annotations.length} 条注释</span>}
      </button>
    </div>
  );
}

function userAttachmentLinks(text: string): ReactNode {
  if (!text.includes("附件：")) return text;
  const nodes: ReactNode[] = [];
  let start = 0;
  for (const match of text.matchAll(FILE_ATTACHMENT_BLOCK)) {
    const ref = parseFileRef(match[2].trim(), { loose: true });
    if (!ref || !/^(?:[A-Za-z]:[\\/]|\/)/.test(ref.path)) continue;
    const offset = match.index + (match[0].startsWith("\n") ? 1 : 0);
    nodes.push(text.slice(start, offset), <FileRefInline key={offset} fileRef={ref}>附件：{match[1]}</FileRefInline>);
    start = match.index + match[0].length;
  }
  return nodes.length ? [...nodes, text.slice(start)] : text;
}

export function UserMessageContent({ text: raw, pasteRanges, localImages = NO_LOCAL_IMAGES, messageKey, toggle, expanded, onEdit }: {
  text: string; pasteRanges?: CliPasteRange[]; localImages?: readonly MessageImage[]; messageKey?: string; toggle?(): void; expanded?: boolean; onEdit?(): void;
}) {
  const openFile = useSessionFileOpener();
  const { text: visible, pastes } = useMemo(() => splitCliPastes(raw, pasteRanges), [raw, pasteRanges]);
  const text = stripLeadingMemoryContext(unwrapPastedContent(visible));
  const media = useMemo(() => parseMessageMedia(text, true), [text]);
  const caption = media.images.length ? media.text : text;
  const parsedAnn = useMemo(() => (caption ? parseSentAnnotations(caption) : { text: "", annotations: [] }), [caption]);
  const bodyText = parsedAnn.annotations.length ? parsedAnn.text : caption;
  const parts = useMemo(() => (bodyText ? parseUserMessageParts(bodyText) : []), [bodyText]);
  const images = localImages.length ? [...localImages, ...media.images] : media.images;
  const hasMedia = images.length > 0;
  // the pictures sit in the message's top-left corner, outside the bubble so they never inflate it;
  // without words they stand on their own
  const plain = parts.length === 0 || isPlainUserMessageParts(parts);
  return <>
    {bodyText ? (
      <div className="cli-bubble" data-media={hasMedia ? true : undefined} data-selectable={toggle ? "" : undefined}
        tabIndex={toggle ? 0 : undefined} role={toggle ? "button" : undefined} aria-expanded={toggle && expanded}
        onClick={event => {
          if (event.target instanceof Element && event.target !== event.currentTarget && event.target.closest("a, button, [data-collapsible='1']")) return;
          toggle?.();
        }}
        onKeyDown={event => {
          if (toggle && event.target === event.currentTarget && (event.key === "Enter" || event.key === " ")) {
            event.preventDefault();
            if (!event.repeat) toggle();
          }
        }}>
        {plain ? (openFile ? userAttachmentLinks(bodyText) : bodyText) : (
          <div className="na-user-parts">
            {parts.map((part, index) => (
              part.kind === "quote"
                ? <UserQuoteCard key={`q-${index}`} text={part.text}/>
                : <div key={`t-${index}`} className="na-user-text">
                    {part.segments.map((seg, segIndex) => (
                      seg.kind === "quoteChip"
                        ? <span key={`c-${segIndex}`} className="na-user-quote-chip">
                            <Quote size={10} aria-hidden="true"/>
                            <span>引用</span>
                          </span>
                        : <span key={`s-${segIndex}`}>{openFile ? userAttachmentLinks(seg.text) : seg.text}</span>
                    ))}
                  </div>
            ))}
          </div>
        )}
      </div>
    ) : null}
    {hasMedia ? <MessageImages images={images} fitImage messageKey={messageKey}/> : null}
    {pastes.length || parsedAnn.annotations.length ? <div className="na-sent-pills">
      {pastes.length ? <SentDetailsPill pastes={pastes} onEdit={bodyText ? undefined : onEdit}/> : null}
      {parsedAnn.annotations.length ? <SentDetailsPill annotations={parsedAnn.annotations}/> : null}
    </div> : null}
  </>;
}
