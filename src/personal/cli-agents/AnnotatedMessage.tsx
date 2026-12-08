import { userErrorText } from "../../lib/http-errors";
import { copyText } from "../../lib/copy-text";
import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { ArrowUp, Copy, MessageSquarePlus, MessageSquareText, Trash2 } from "lucide-react";
import type { Note } from "./WorkbenchReview";

interface PinLayout {
  note: Note;
  num: number;
  left: number;
  top: number;
  draft?: boolean;
}

interface EditState {
  note: Note;
  x: number;
  top: number;
  bottom: number;
  writing: boolean;
}

function samePins(a: readonly PinLayout[], b: readonly PinLayout[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (
      a[i].note.id !== b[i].note.id
      || a[i].num !== b[i].num
      || a[i].draft !== b[i].draft
      || Math.round(a[i].left) !== Math.round(b[i].left)
      || Math.round(a[i].top) !== Math.round(b[i].top)
    ) {
      return false;
    }
  }
  return true;
}

const SHARED_HIGHLIGHT_NAME = "na-annotation";
const sharedHighlightRanges = new Map<string, Range[]>();

function syncSharedHighlight(ownerKey: string, ranges: Range[]): void {
  if (!globalThis.CSS?.highlights || typeof Highlight === "undefined") return;
  if (ranges.length) sharedHighlightRanges.set(ownerKey, ranges);
  else sharedHighlightRanges.delete(ownerKey);
  if (sharedHighlightRanges.size === 0) {
    CSS.highlights.delete(SHARED_HIGHLIGHT_NAME);
    return;
  }
  const all: Range[] = [];
  for (const list of sharedHighlightRanges.values()) {
    for (const r of list) all.push(r);
  }
  if (all.length) CSS.highlights.set(SHARED_HIGHLIGHT_NAME, new Highlight(...all));
  else CSS.highlights.delete(SHARED_HIGHLIGHT_NAME);
}

export function AnnotatedMessage({ id, notes, onNotes, onSide, children }: { onSide?(quote: string, message: string): Promise<void>; id: string; notes: Note[]; onNotes(next: Note[]): void; children: ReactNode }) {
  const rootRef = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [edit, setEdit] = useState<EditState | null>(null);
  const [body, setBody] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [pins, setPins] = useState<PinLayout[]>([]);
  const own = useMemo(() => notes.filter((n) => n.message === id), [notes, id]);
  const indexById = useMemo(() => (own.length ? new Map(notes.map((n, index) => [n.id, index + 1])) : null), [notes, own.length]);
  const draftNote = edit?.writing && edit.note.message === id && !own.some((n) => n.id === edit.note.id) ? edit.note : null;
  const highlightOwner = useId();
  const hasActiveNotes = own.length > 0 || draftNote !== null;

  useEffect(() => {
    if (!hasActiveNotes) {
      syncSharedHighlight(highlightOwner, []);
      setPins((prev) => (prev.length ? [] : prev));
      return;
    }
    const el = content.current;
    const root = rootRef.current;
    if (!el || !root) return;
    const activeNotes: Array<{ note: Note; num: number; draft?: boolean }> = own.map((note) => ({
      note,
      num: indexById?.get(note.id) ?? note.num,
    }));
    if (draftNote) {
      activeNotes.push({ note: draftNote, num: notes.length + 1, draft: true });
    }

    function repaint() {
      if (!el || !root) return;
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      const nodes: Array<{ text: Node; offset: number }> = [];
      let at = 0;
      for (let text = walker.nextNode(); text; text = walker.nextNode()) {
        nodes.push({ text, offset: at });
        at += text.textContent?.length || 0;
      }
      const rootRect = root.getBoundingClientRect();
      const ranges: Range[] = [];
      const nextPins: PinLayout[] = [];
      for (const entry of activeNotes) {
        const { note } = entry;
        const start = nodes.find((n) => n.offset + (n.text.textContent?.length || 0) > note.start);
        const end = nodes.find((n) => n.offset + (n.text.textContent?.length || 0) >= note.end);
        if (!start || !end) continue;
        const r = document.createRange();
        r.setStart(start.text, note.start - start.offset);
        r.setEnd(end.text, note.end - end.offset);
        if (r.toString() !== note.quote) continue;
        ranges.push(r);
        const rawRects = typeof r.getClientRects === "function" ? Array.from(r.getClientRects()) : [];
        const visibleRects = rawRects.filter((rect) => rect.width > 0 || rect.height > 0);
        const anchorRect = visibleRects[0] ?? (typeof r.getBoundingClientRect === "function" ? r.getBoundingClientRect() : null);
        if (anchorRect && (anchorRect.width > 0 || anchorRect.height > 0)) {
          const rawLeft = anchorRect.right - rootRect.left;
          const clampedLeft = rootRect.width > 24 ? Math.min(Math.max(12, rawLeft), rootRect.width - 10) : rawLeft;
          nextPins.push({
            note,
            num: entry.num,
            left: clampedLeft,
            top: anchorRect.top - rootRect.top,
            draft: entry.draft,
          });
        }
      }
      syncSharedHighlight(highlightOwner, ranges);
      setPins((prev) => (samePins(prev, nextPins) ? prev : nextPins));
    }

    repaint();
    const mutationObserver = new MutationObserver(repaint);
    mutationObserver.observe(el, { childList: true, characterData: true, subtree: true });
    const resizeObserver = typeof ResizeObserver !== "undefined" ? new ResizeObserver(repaint) : null;
    resizeObserver?.observe(el);
    return () => {
      mutationObserver.disconnect();
      resizeObserver?.disconnect();
      syncSharedHighlight(highlightOwner, []);
    };
  }, [hasActiveNotes, highlightOwner, id, own, draftNote, indexById, notes.length]);

  function select() {
    const s = getSelection();
    const el = content.current;
    if (!el || !s?.rangeCount || s.isCollapsed) return;
    const range = s.getRangeAt(0);
    if (!el.contains(range.startContainer) || !el.contains(range.endContainer)) return;
    const quote = range.toString();
    if (!quote.trim()) return;
    const before = range.cloneRange();
    before.selectNodeContents(el);
    before.setEnd(range.startContainer, range.startOffset);
    const start = before.toString().length;
    const box = range.getBoundingClientRect();
    const found = own.find((n) => n.start === start && n.quote === quote);
    setError("");
    setBody(found?.body || "");
    setEdit({
      note: found || { id: crypto.randomUUID(), message: id, start, end: start + quote.length, quote, body: "", num: Math.max(0, ...notes.map((n) => n.num)) + 1 },
      x: box.left,
      top: box.top,
      bottom: box.bottom,
      writing: false,
    });
  }

  const editor = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!edit) return;
    const outside = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (editor.current?.contains(target)) return;
      if (target instanceof Element && target.closest(".na-ann-badge")) return;
      setEdit(null);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") setEdit(null);
    };
    const selectionChanged = () => {
      const selection = document.getSelection();
      if (!selection?.rangeCount || selection.isCollapsed || selection.toString() !== edit.note.quote) {
        setEdit(null);
        return;
      }
      const range = selection.getRangeAt(0);
      if (!content.current?.contains(range.startContainer) || !content.current.contains(range.endContainer)) setEdit(null);
    };
    document.addEventListener("keydown", escape);
    document.addEventListener("pointerdown", outside);
    if (!edit.writing) {
      document.addEventListener("selectionchange", selectionChanged);
      selectionChanged();
    }
    return () => {
      document.removeEventListener("keydown", escape);
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("selectionchange", selectionChanged);
    };
  }, [edit]);

  async function copySelection(quote: string) {
    setPending(true);
    setError("");
    try {
      if (await copyText(quote) === "copied") {
        setEdit(null);
        document.getSelection()?.removeAllRanges();
      } else {
        setError("复制失败");
      }
    } finally {
      setPending(false);
    }
  }

  function save() {
    if (!edit || !body.trim()) return;
    const trimmed = body.trim();
    const exists = notes.some((n) => n.id === edit.note.id);
    const next = exists
      ? notes.map((n) => (n.id === edit.note.id ? { ...n, body: trimmed } : n))
      : [...notes, { ...edit.note, body: trimmed }];
    onNotes(next);
    setEdit(null);
    getSelection()?.removeAllRanges();
  }

  const anchoredIds = new Set(pins.map((p) => p.note.id));
  const fallbackNotes = own.filter((n) => !anchoredIds.has(n.id));

  const openExisting = (note: Note, anchorEl: HTMLElement) => {
    if (edit?.writing && edit.note.id === note.id) {
      setEdit(null);
      return;
    }
    const box = anchorEl.getBoundingClientRect();
    setError("");
    setBody(note.body);
    setEdit({
      note,
      x: Math.max(12, box.left - 120),
      top: box.top,
      bottom: box.bottom,
      writing: true,
    });
  };

  const editorStyle = edit ? (() => {
    const vw = typeof innerWidth === "number" ? innerWidth : 1024;
    const vh = typeof innerHeight === "number" ? innerHeight : 768;
    if (edit.writing) {
      const width = Math.min(340, vw - 24);
      const left = Math.max(12, Math.min(edit.x, vw - width - 12));
      const top = edit.top >= 64 ? edit.top - 54 : Math.min(edit.bottom + 10, vh - 60);
      return { left, top, width };
    }
    const estWidth = onSide ? 268 : 168;
    const left = Math.max(10, Math.min(edit.x, vw - estWidth - 10));
    const top = edit.top >= 56 ? edit.top - 46 : Math.min(edit.bottom + 8, vh - 52);
    return { left, top };
  })() : undefined;

  const isExistingNote = edit ? own.some((n) => n.id === edit.note.id) : false;

  return (
    <div ref={rootRef} className="na-annotated">
      <div
        ref={content}
        onMouseUp={select}
        onContextMenu={(e) => {
          if (getSelection()?.toString()) {
            e.preventDefault();
            select();
          }
        }}
      >
        {children}
      </div>
      {pins.map((pin) => (
        <button
          key={pin.note.id}
          type="button"
          className="na-ann-badge"
          data-active={edit?.writing && edit.note.id === pin.note.id ? "1" : undefined}
          data-draft={pin.draft ? "1" : undefined}
          style={{ left: pin.left, top: pin.top }}
          aria-label={`注释 ${pin.num}`}
          title={pin.note.body ? `${pin.note.quote} — ${pin.note.body}` : pin.note.quote}
          onClick={(e) => {
            if (pin.draft) return;
            openExisting(pin.note, e.currentTarget);
          }}
        >
          {pin.num}
        </button>
      ))}
      {fallbackNotes.length > 0 && (
        <div className="na-ann-fallback">
          {fallbackNotes.map((n) => {
            const num = indexById?.get(n.id) ?? n.num;
            return (
              <button
                key={n.id}
                type="button"
                className="na-ann-badge is-inline"
                data-active={edit?.writing && edit.note.id === n.id ? "1" : undefined}
                title={`${n.quote} — ${n.body}`}
                onClick={(e) => openExisting(n, e.currentTarget)}
              >
                {num}
              </button>
            );
          })}
        </div>
      )}
      {edit && createPortal(
        <div
          ref={editor}
          className="na-note-editor"
          data-mode={edit.writing ? "write" : "menu"}
          onPointerDown={(event) => { if (!edit.writing) event.preventDefault(); }}
          style={editorStyle}
        >
          {edit.writing ? (
            <div className="na-note-pill">
              <input
                type="text"
                autoFocus
                className="na-note-input"
                aria-label="注释内容"
                placeholder="注释"
                value={body}
                onChange={(e) => setBody(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.nativeEvent.isComposing && !e.shiftKey && !e.ctrlKey && !e.metaKey) {
                    e.preventDefault();
                    save();
                  }
                }}
              />
              {isExistingNote ? (
                <button
                  type="button"
                  className="na-delete-note"
                  aria-label="删除注释"
                  title="删除注释"
                  onClick={() => {
                    onNotes(notes.filter((n) => n.id !== edit.note.id));
                    setEdit(null);
                    getSelection()?.removeAllRanges();
                  }}
                >
                  <Trash2 size={14} aria-hidden="true"/>
                </button>
              ) : null}
              <button
                type="button"
                className="na-save-note"
                aria-label="保存注释"
                title="保存注释"
                disabled={!body.trim()}
                onClick={save}
              >
                <ArrowUp size={15} strokeWidth={2.2} aria-hidden="true"/>
              </button>
            </div>
          ) : (
            <div className="na-note-menu">
              <button type="button" disabled={pending} onClick={() => void copySelection(edit.note.quote)}><Copy size={13} aria-hidden="true"/>复制</button>
              <button type="button" disabled={pending} onClick={() => setEdit({ ...edit, writing: true })}><MessageSquareText size={13} aria-hidden="true"/>添加注释</button>
              {onSide ? (
                <button
                  type="button"
                  disabled={pending}
                  onClick={async () => {
                    setPending(true);
                    setError("");
                    try {
                      await onSide(edit.note.quote, id);
                      setEdit(null);
                      getSelection()?.removeAllRanges();
                    } catch (e) {
                      setError(userErrorText(e));
                    } finally {
                      setPending(false);
                    }
                  }}
                >
                  <MessageSquarePlus size={13} aria-hidden="true"/>{pending ? "正在打开…" : "发起侧边会话"}
                </button>
              ) : null}
              {error ? <small role="alert">{error}</small> : null}
            </div>
          )}
        </div>,
        document.body,
      )}
    </div>
  );
}
