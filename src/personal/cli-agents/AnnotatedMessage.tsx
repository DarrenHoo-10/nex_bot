import { userErrorText } from "../../lib/http-errors";
import { copyText } from "../../lib/copy-text";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { ArrowUp, Copy, MessageSquarePlus, MessageSquareText, Trash2 } from "lucide-react";
import type { Note } from "./WorkbenchReview";
import { noteContext, noteOffset } from "./note-anchor";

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
      a[i].note !== b[i].note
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

const selectionHandlers = new WeakMap<Element, () => void>();
let selectionListenerCount = 0;
let selectionFrame = 0;

function onDocumentSelectionChange(): void {
  if (selectionFrame) cancelAnimationFrame(selectionFrame);
  selectionFrame = requestAnimationFrame(() => {
    selectionFrame = 0;
    const selection = document.getSelection();
    if (!selection?.rangeCount || selection.isCollapsed) return;
    const range = selection.getRangeAt(0);
    const startNode = range.startContainer;
    const element = startNode instanceof Element ? startNode : startNode.parentElement;
    const host = element?.closest("[data-na-annotated-content]");
    if (!host || !host.contains(range.endContainer)) return;
    selectionHandlers.get(host)?.();
  });
}

function registerSelectionHandler(el: Element, handler: () => void): () => void {
  selectionHandlers.set(el, handler);
  if (selectionListenerCount === 0) {
    document.addEventListener("selectionchange", onDocumentSelectionChange);
  }
  selectionListenerCount += 1;
  return () => {
    selectionHandlers.delete(el);
    selectionListenerCount = Math.max(0, selectionListenerCount - 1);
    if (selectionListenerCount === 0) {
      if (selectionFrame) {
        cancelAnimationFrame(selectionFrame);
        selectionFrame = 0;
      }
      document.removeEventListener("selectionchange", onDocumentSelectionChange);
    }
  };
}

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

export function AnnotatedMessage({ id, notes, onNotes, onSide, disabled = false, children }: { onSide?(quote: string, message: string): Promise<void>; id: string; notes: Note[]; onNotes(next: Note[]): void; disabled?: boolean; children: ReactNode }) {
  const rootRef = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [edit, setEdit] = useState<EditState | null>(null);
  const [body, setBody] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [pins, setPins] = useState<PinLayout[]>([]);
  const draggingRef = useRef(false);
  const lastPointerTypeRef = useRef("");
  const writingRef = useRef(false);
  writingRef.current = Boolean(edit?.writing);
  const disabledRef = useRef(disabled);
  disabledRef.current = disabled;
  useEffect(() => {
    if (disabled) setEdit(null);
  }, [disabled]);
  const own = useMemo(() => notes.filter((n) => n.message === id), [notes, id]);
  const indexById = useMemo(() => (own.length ? new Map(notes.map((n, index) => [n.id, index + 1])) : null), [notes, own.length]);
  const draftNote = edit?.writing && edit.note.message === id && !own.some((n) => n.id === edit.note.id) ? edit.note : null;
  const highlightOwner = useId();
  const hasActiveNotes = !disabled && (own.length > 0 || draftNote !== null);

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
      let rendered = "";
      for (let text = walker.nextNode(); text; text = walker.nextNode()) {
        nodes.push({ text, offset: rendered.length });
        rendered += text.textContent ?? "";
      }
      const rootRect = root.getBoundingClientRect();
      const ranges: Range[] = [];
      const nextPins: PinLayout[] = [];
      for (const entry of activeNotes) {
        const { note } = entry;
        const from = noteOffset(rendered, note);
        if (from === undefined) continue;
        const to = from + note.quote.length;
        const start = nodes.find((n) => n.offset + (n.text.textContent?.length || 0) > from);
        const end = nodes.find((n) => n.offset + (n.text.textContent?.length || 0) >= to);
        if (!start || !end) continue;
        const r = document.createRange();
        r.setStart(start.text, from - start.offset);
        r.setEnd(end.text, to - end.offset);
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
    if (disabledRef.current) return;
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
    const end = start + quote.length;
    const rendered = el.textContent ?? "";
    const rawBox = range.getBoundingClientRect();
    const firstRect = typeof range.getClientRects === "function"
      ? Array.from(range.getClientRects()).find((rect) => rect.width > 0 || rect.height > 0)
      : undefined;
    const box = rawBox.width > 0 || rawBox.height > 0 ? rawBox : (firstRect ?? rawBox);
    const found = own.find((n) => n.quote === quote && noteOffset(rendered, n) === start);
    setError("");
    setBody(found?.body || "");
    setEdit({
      note: found || {
        id: crypto.randomUUID(), message: id, start, end, quote, context: noteContext(rendered, start, end),
        body: "", num: Math.max(0, ...notes.map((n) => n.num)) + 1,
      },
      x: box.left,
      top: box.top,
      bottom: box.bottom,
      writing: false,
    });
  }

  const editor = useRef<HTMLDivElement>(null);
  const menuVisible = !disabled && edit?.writing === false;
  useLayoutEffect(() => {
    if (!menuVisible || document.documentElement.dataset.platform !== "android") return;
    const notify = (visible: boolean) => window.dispatchEvent(new CustomEvent("nex-android-message-menu", { detail: visible }));
    notify(true);
    return () => { notify(false); };
  }, [menuVisible]);

  useEffect(() => {
    if (!edit) return;
    const outside = (event: Event) => {
      const target = event.target as Node | null;
      if (editor.current?.contains(target)) return;
      if (rootRef.current?.querySelector('.na-ann-badge[data-active="1"]')?.contains(target)) return;
      setEdit(null);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") setEdit(null);
    };
    const selectionChanged = () => {
      const selection = document.getSelection();
      if (!selection?.rangeCount || selection.isCollapsed) {
        setEdit(null);
        return;
      }
      const range = selection.getRangeAt(0);
      if (
        !content.current?.contains(range.startContainer)
        || !content.current.contains(range.endContainer)
      ) {
        setEdit(null);
        return;
      }
      if (range.toString() !== edit.note.quote) {
        if (draggingRef.current) setEdit(null);
        else selectRef.current();
      }
    };
    const dismissMenu = () => setEdit(null);
    const scrollHost = rootRef.current?.closest(".transcript, .cli-transcript");
    document.addEventListener("keydown", escape);
    document.addEventListener("pointerdown", outside, true);
    // The selection menu opens on mouseup, just before the same gesture's click.
    if (edit.writing) document.addEventListener("click", outside, true);
    else {
      document.addEventListener("selectionchange", selectionChanged);
      scrollHost?.addEventListener("scroll", dismissMenu, { passive: true });
      window.addEventListener("resize", dismissMenu);
      selectionChanged();
    }
    return () => {
      document.removeEventListener("keydown", escape);
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("click", outside, true);
      document.removeEventListener("selectionchange", selectionChanged);
      scrollHost?.removeEventListener("scroll", dismissMenu);
      window.removeEventListener("resize", dismissMenu);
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
    // the selection bar docks under the selected words, above them only near the bottom (§11)
    const estWidth = onSide ? 300 : 190;
    const left = Math.max(10, Math.min(edit.x, vw - estWidth - 10));
    const top = edit.bottom + 8 + 44 < vh ? edit.bottom + 8 : Math.max(8, edit.top - 48);
    return { left, top };
  })() : undefined;

  const dragCleanup = useRef<(() => void) | null>(null);
  const selectRef = useRef(select);
  selectRef.current = select;
  const startDrag = () => {
    dragCleanup.current?.();
    draggingRef.current = true;
    setEdit((current) => (current && !current.writing ? null : current));
    const finish = () => {
      dragCleanup.current?.();
      dragCleanup.current = null;
      draggingRef.current = false;
      selectRef.current();
    };
    window.addEventListener("mouseup", finish, { once: true });
    window.addEventListener("pointerup", finish, { once: true });
    window.addEventListener("pointercancel", finish, { once: true });
    dragCleanup.current = () => {
      window.removeEventListener("mouseup", finish);
      window.removeEventListener("pointerup", finish);
      window.removeEventListener("pointercancel", finish);
    };
  };
  useEffect(() => {
    const el = content.current;
    if (!el || disabled) return;
    return registerSelectionHandler(el, () => {
      if (disabledRef.current || draggingRef.current || writingRef.current) return;
      selectRef.current();
    });
  }, [disabled]);
  useEffect(() => () => {
    dragCleanup.current?.();
    dragCleanup.current = null;
    draggingRef.current = false;
  }, []);

  const isExistingNote = edit ? own.some((n) => n.id === edit.note.id) : false;

  return (
    <div ref={rootRef} className="na-annotated">
      <div
        ref={content}
        data-na-annotated-content="1"
        onPointerDown={(event) => {
          lastPointerTypeRef.current = event.pointerType;
          if (disabled || event.button !== 0 || event.pointerType === "touch") return;
          startDrag();
        }}
        onMouseDown={(event) => {
          if (disabled || event.button !== 0 || lastPointerTypeRef.current === "touch" || draggingRef.current) return;
          startDrag();
        }}
        onMouseUp={() => {
          dragCleanup.current?.();
          dragCleanup.current = null;
          draggingRef.current = false;
          select();
        }}
        onContextMenu={(e) => {
          if (disabled) return;
          const selection = getSelection();
          if (selection && selection.rangeCount && !selection.isCollapsed && selection.getRangeAt(0).toString().trim()) {
            e.preventDefault();
            select();
          }
        }}
      >
        {children}
      </div>
      {!disabled && pins.map((pin) => (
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
                  if (e.key === "Enter" && !e.nativeEvent.isComposing && e.nativeEvent.keyCode !== 229 && !e.shiftKey && !e.ctrlKey && !e.metaKey) {
                    e.preventDefault();
                    if (!e.repeat) save();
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
        // inside the stage, so the menu takes the workspace's colours and dark mode
        rootRef.current?.closest(".workspace-stage") ?? document.body,
      )}
    </div>
  );
}
