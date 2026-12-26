import { useEffect, useRef, useState } from "react";
import { Check, MessageSquareText, Pencil, Trash2, X } from "lucide-react";
import type { Note } from "../cli-agents/WorkbenchReview";

export function formatNotesForSend(notes: readonly Note[]): string[] {
  return notes.map((note) => `引用「${note.quote}」\n注释：${note.body}`);
}

export function ComposerNotesControl({
  notes,
  disabled,
  onChange,
  onFocusComposer,
}: {
  notes: readonly Note[];
  disabled?: boolean;
  onChange(next: Note[]): void;
  onFocusComposer?(): void;
}) {
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<{ id: string; body: string } | null>(null);
  const chipRef = useRef<HTMLSpanElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!notes.length) {
      setOpen(false);
      setEditing(null);
    }
  }, [notes.length]);

  useEffect(() => {
    if (!open) return;
    const outside = (event: Event) => {
      const target = event.target as Node | null;
      if (chipRef.current?.contains(target) || popoverRef.current?.contains(target)) return;
      setOpen(false);
      setEditing(null);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      setEditing(null);
    };
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  if (!notes.length) return null;

  return (
    <>
      <div className="na-composer-chips">
        <span ref={chipRef} className="na-notes-chip" data-open={open ? "1" : undefined}>
          <button
            type="button"
            className="na-notes-chip-toggle"
            data-panel-trigger="notes"
            aria-expanded={open}
            disabled={disabled}
            title={notes.map((n, index) => `${index + 1}. ${n.quote} — ${n.body}`).join("\n")}
            onClick={() => {
              setEditing(null);
              setOpen((current) => !current);
            }}
          >
            <MessageSquareText size={14} aria-hidden="true"/>
            <span>{notes.length} 条注释</span>
          </button>
          <button
            type="button"
            className="na-notes-chip-close"
            aria-label="清除待发送注释"
            title="清除待发送注释"
            disabled={disabled}
            onClick={() => {
              onChange([]);
              setEditing(null);
              setOpen(false);
              onFocusComposer?.();
            }}
          >
            <X size={12} aria-hidden="true"/>
          </button>
        </span>
      </div>
      {open ? (
        <div ref={popoverRef} className="na-compose-pop" data-panel="notes">
          <div className="na-notes-list" role="list" aria-label="注释列表">
            {notes.map((note, index) => {
              const isEditing = editing?.id === note.id;
              const commitEdit = () => {
                if (!editing || editing.id !== note.id) return;
                const trimmed = editing.body.trim();
                if (!trimmed) return;
                onChange(notes.map((entry) => (entry.id === note.id ? { ...entry, body: trimmed } : entry)));
                setEditing(null);
                setOpen(false);
                onFocusComposer?.();
              };
              const removeNote = () => {
                const next = notes.filter((entry) => entry.id !== note.id);
                onChange(next);
                if (editing?.id === note.id) setEditing(null);
                if (!next.length) setOpen(false);
              };
              return (
                <div key={note.id} className="na-note-row" role="listitem">
                  <span className="na-note-index">{index + 1}.</span>
                  <div className="na-note-content">
                    <div className="na-note-label">所选文本:</div>
                    <div className="na-note-quote">{note.quote}</div>
                    <div className="na-note-label is-comment">用户评论:</div>
                    {isEditing ? (
                      <div className="na-note-edit-row">
                        <input
                          type="text"
                          autoFocus
                          className="na-note-edit-input"
                          aria-label="编辑注释内容"
                          value={editing.body}
                          onChange={(e) => setEditing({ id: note.id, body: e.target.value })}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                              e.preventDefault();
                              commitEdit();
                            }
                          }}
                        />
                        <button
                          type="button"
                          className="na-note-edit-save"
                          aria-label="保存注释"
                          title="保存"
                          disabled={!editing.body.trim()}
                          onClick={commitEdit}
                        >
                          <Check size={13} strokeWidth={2.4}/>
                        </button>
                        <button
                          type="button"
                          className="na-note-edit-cancel"
                          aria-label="取消编辑"
                          title="取消"
                          onClick={() => setEditing(null)}
                        >
                          <X size={13}/>
                        </button>
                      </div>
                    ) : (
                      <div className="na-note-comment">{note.body}</div>
                    )}
                  </div>
                  <div className="na-note-row-actions">
                    <button
                      type="button"
                      className="na-note-icon-btn"
                      aria-label={`编辑注释 ${index + 1}`}
                      title="编辑"
                      disabled={disabled}
                      onClick={() => setEditing(isEditing ? null : { id: note.id, body: note.body })}
                    >
                      <Pencil size={14} aria-hidden="true"/>
                    </button>
                    <button
                      type="button"
                      className="na-note-icon-btn is-danger"
                      aria-label={`删除注释 ${index + 1}`}
                      title="删除"
                      disabled={disabled}
                      onClick={removeNote}
                    >
                      <Trash2 size={14} aria-hidden="true"/>
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      ) : null}
    </>
  );
}
