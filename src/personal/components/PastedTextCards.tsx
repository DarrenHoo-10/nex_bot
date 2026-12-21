import { memo, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Check, Copy, FileText, Trash2, X } from "lucide-react";
import { copyText } from "../../lib/copy-text";
import { PASTE_CARD_LABEL, pastedTextPreview, type PastedTextCard } from "../paste-cards";
import "./pasted-text-cards.css";

export const PastedTextCards = memo(function PastedTextCards({
  cards,
  disabled = false,
  lockedIds,
  onInspect,
  onExpand,
  onRemove,
}: {
  cards: readonly PastedTextCard[];
  disabled?: boolean;
  lockedIds?: ReadonlySet<string>;
  onInspect?(card: PastedTextCard): void;
  onExpand?(card: PastedTextCard): void;
  onRemove(card: PastedTextCard): void;
}) {
  const [previewId, setPreviewId] = useState<string | null>(null);
  const previewCard = !onInspect && previewId ? cards.find((card) => card.id === previewId) ?? null : null;
  const previewLocked = Boolean(disabled || (previewCard && lockedIds?.has(previewCard.id)));
  useEffect(() => {
    if (previewId && !previewCard) setPreviewId(null);
  }, [previewId, previewCard]);
  if (!cards.length) return null;
  return (
    <>
      <div className="paste-card-list" role="list" aria-label="粘贴文本卡片">
        {cards.map((card, index) => {
          const cardLocked = disabled || Boolean(lockedIds?.has(card.id));
          const inspectLabel = cards.length > 1 ? `查看第 ${index + 1} 段${PASTE_CARD_LABEL}` : `查看${PASTE_CARD_LABEL}`;
          const removeLabel = cards.length > 1 ? `移除第 ${index + 1} 段${PASTE_CARD_LABEL}` : `移除${PASTE_CARD_LABEL}`;
          const preview = pastedTextPreview(card.content);
          return (
            <div key={card.id} className="paste-card" role="listitem" data-testid="paste-text-card">
              <button
                type="button"
                className="paste-card-main"
                aria-label={inspectLabel}
                title={preview}
                onClick={() => (onInspect ? onInspect(card) : setPreviewId(card.id))}
              >
                <span className="paste-card-icon-tile" aria-hidden="true"><FileText size={24} className="paste-card-icon" /></span>
                <span className="paste-card-copy">
                  <span className="paste-card-preview">{preview}</span>
                  <span className="paste-card-label">{PASTE_CARD_LABEL}</span>
                </span>
              </button>
              <button
                type="button"
                className="paste-card-remove"
                aria-label={removeLabel}
                title="移除"
                disabled={cardLocked}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => { if (!cardLocked) onRemove(card); }}
              >
                <X size={12} aria-hidden="true" />
              </button>
            </div>
          );
        })}
      </div>
      {previewCard ? (
        <PastedTextPreviewDialog
          card={previewCard}
          onExpand={!previewLocked && onExpand ? () => onExpand(previewCard) : undefined}
          onRemove={!previewLocked ? () => onRemove(previewCard) : undefined}
          onClose={() => setPreviewId(null)}
        />
      ) : null}
    </>
  );
});

function PastedTextPreviewDialog({
  card,
  onExpand,
  onRemove,
  onClose,
}: {
  card: PastedTextCard;
  onExpand?: () => void;
  onRemove?: () => void;
  onClose: () => void;
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    dialog.dataset.dark = document.documentElement.dataset.dark ?? dialog.closest<HTMLElement>("[data-dark]")?.dataset.dark ?? "0";
    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    return () => {
      if (dialog.open) {
        if (typeof dialog.close === "function") dialog.close();
        else dialog.removeAttribute("open");
      }
    };
  }, []);
  const closeNow = () => {
    const dialog = dialogRef.current;
    if (dialog?.open) {
      if (typeof dialog.close === "function") dialog.close();
      else dialog.removeAttribute("open");
    }
    onClose();
  };
  return (
    <dialog
      ref={dialogRef}
      className="paste-preview-dialog"
      aria-label="粘贴文本全文"
      onCancel={(event) => {
        event.preventDefault();
        closeNow();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) closeNow();
      }}
    >
      <PastedTextPreviewPane card={card} onExpand={onExpand} onRemove={onRemove} onClose={closeNow} />
    </dialog>
  );
}

export function PastedTextPreviewPane({
  card,
  onExpand,
  onRemove,
  onClose,
  className,
}: {
  card: PastedTextCard;
  onExpand?: () => void;
  onRemove?: () => void;
  onClose: () => void;
  className?: string;
}) {
  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">("idle");
  const timerRef = useRef<number | undefined>(undefined);
  const mountedRef = useRef(true);
  const activeCardIdRef = useRef(card.id);
  activeCardIdRef.current = card.id;
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (timerRef.current !== undefined) window.clearTimeout(timerRef.current);
    };
  }, []);
  useEffect(() => {
    setCopyState("idle");
    if (timerRef.current !== undefined) {
      window.clearTimeout(timerRef.current);
      timerRef.current = undefined;
    }
  }, [card.id]);
  const copyAll = () => {
    const cardId = card.id;
    const content = card.content;
    const write = async (): Promise<boolean> => {
      const result = await copyText(content);
      if (result === "copied") return true;
      // `copyText` skips whitespace-only payloads; preserve pasted whitespace verbatim when copying.
      if (result === "empty" && content.length > 0 && navigator.clipboard?.writeText) {
        try {
          await navigator.clipboard.writeText(content);
          return true;
        } catch {
          return false;
        }
      }
      return false;
    };
    void write().then((ok) => {
      if (!mountedRef.current || activeCardIdRef.current !== cardId) return;
      setCopyState(ok ? "copied" : "failed");
      if (timerRef.current !== undefined) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => {
        timerRef.current = undefined;
        setCopyState("idle");
      }, 1500);
    });
  };
  return (
    <section className={className ? `paste-preview-pane ${className}` : "paste-preview-pane"} aria-label="粘贴文本全文">
      <header className="paste-preview-head">
        <div className="paste-preview-title">
          <FileText size={15} aria-hidden="true" />
          <strong>{PASTE_CARD_LABEL}</strong>
        </div>
        <div className="paste-preview-actions">
          {onExpand ? (
            <button type="button" className="paste-preview-btn" title="展开回输入框编辑" onClick={() => { onClose(); onExpand(); }}>
              展开编辑
            </button>
          ) : null}
          <button type="button" className="paste-preview-btn" onClick={copyAll}>
            {copyState === "copied" ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
            <span>{copyState === "copied" ? "已复制" : copyState === "failed" ? "复制失败" : "复制"}</span>
          </button>
          {onRemove ? (
            <button type="button" className="paste-preview-btn paste-preview-btn-danger" aria-label={`移除${PASTE_CARD_LABEL}`} onClick={() => { onRemove(); onClose(); }}>
              <Trash2 size={13} aria-hidden="true" />
              <span>移除</span>
            </button>
          ) : null}
          <button type="button" className="paste-card-remove" aria-label="关闭全文预览" title="关闭" onClick={onClose}>
            <X size={15} aria-hidden="true" />
          </button>
        </div>
      </header>
      <div className="paste-preview-body">
        <pre className="paste-preview-content">{card.content}</pre>
      </div>
    </section>
  );
}
