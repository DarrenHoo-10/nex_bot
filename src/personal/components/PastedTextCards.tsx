import { useState } from "react";
import { Check, Copy, FileText, X } from "lucide-react";
import type { PastedTextCard } from "../paste-cards";
import "./pasted-text-cards.css";

export function PastedTextCards({
  cards,
  disabled = false,
  onInspect,
  onExpand,
  onRemove,
}: {
  cards: readonly PastedTextCard[];
  disabled?: boolean;
  onInspect?(card: PastedTextCard): void;
  onExpand(card: PastedTextCard): void;
  onRemove(card: PastedTextCard): void;
}) {
  if (!cards.length) return null;
  return (
    <div className="paste-card-list" role="list" aria-label="粘贴文本卡片">
      {cards.map((card) => (
        <div key={card.id} className="paste-card" role="listitem" data-testid="paste-text-card">
          <button
            type="button"
            className="paste-card-main"
            title={onInspect ? `${card.preview}（点击在右侧查看全文）` : card.preview}
            onClick={() => onInspect?.(card)}
          >
            <FileText size={14} className="paste-card-icon" aria-hidden="true" />
            <span className="paste-card-preview">{card.preview}</span>
            <span className="paste-card-count">{card.charCount} 字</span>
          </button>
          <button
            type="button"
            className="paste-card-expand"
            disabled={disabled}
            onClick={() => onExpand(card)}
          >
            在文本框中显示
          </button>
          <button
            type="button"
            className="paste-card-remove"
            aria-label="移除粘贴文本"
            title="移除"
            disabled={disabled}
            onClick={() => onRemove(card)}
          >
            <X size={12} aria-hidden="true" />
          </button>
        </div>
      ))}
    </div>
  );
}

export function PastedTextPreviewPane({
  card,
  onExpand,
  onClose,
  className,
}: {
  card: PastedTextCard;
  onExpand?: () => void;
  onClose: () => void;
  className?: string;
}) {
  const [copied, setCopied] = useState(false);
  const lineCount = card.content.split(/\r?\n/).length;
  const copyAll = () => {
    void navigator.clipboard?.writeText(card.content).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    }).catch(() => {});
  };
  return (
    <section className={className ? `paste-preview-pane ${className}` : "paste-preview-pane"} aria-label="粘贴文本全文">
      <header className="paste-preview-head">
        <div className="paste-preview-title">
          <FileText size={15} aria-hidden="true" />
          <strong title={card.preview}>{card.preview}</strong>
          <span className="paste-preview-meta">{card.charCount} 字 · {lineCount} 行</span>
        </div>
        <div className="paste-preview-actions">
          {onExpand ? (
            <button type="button" className="paste-preview-btn" onClick={() => { onExpand(); onClose(); }}>
              在文本框中显示
            </button>
          ) : null}
          <button type="button" className="paste-preview-btn" onClick={copyAll}>
            {copied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
            <span>{copied ? "已复制" : "复制"}</span>
          </button>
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
