import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  ChevronLeft,
  ChevronRight,
  Download,
  ExternalLink,
  FileText,
  ImageOff,
  X,
} from "lucide-react";
import type { TodoAttachment } from "../../../shared/personal-todos";
import { desktop } from "../api";
import { usePersistentPreview } from "../use-persistent-preview";

function portalRoot(): HTMLElement {
  return document.querySelector<HTMLElement>(".rk-workspace") ?? document.body;
}

function isImageAttachment(attachment: TodoAttachment): boolean {
  return attachment.mime.startsWith("image/");
}

function fullInlineUrl(attachment: TodoAttachment): string {
  return isImageAttachment(attachment) ? `${attachment.url}?preview=1` : attachment.url;
}

async function downloadAttachment(attachment: TodoAttachment): Promise<void> {
  if (desktop?.downloadAttachment) {
    await desktop.downloadAttachment(attachment.url, attachment.name);
    return;
  }
  const link = document.createElement("a");
  link.href = attachment.url;
  link.download = attachment.name;
  link.rel = "noopener";
  document.body.append(link);
  link.click();
  link.remove();
}

function TodoAttachmentThumb({
  attachment,
  onOpen,
}: {
  attachment: TodoAttachment;
  onOpen(): void;
}) {
  const buttonRef = useRef<HTMLButtonElement>(null);
  const source = usePersistentPreview(attachment.previewUrl, buttonRef);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    setFailed(false);
  }, [source]);

  return (
    <button
      ref={buttonRef}
      type="button"
      className="todo-attachment-thumb"
      aria-label={`查看图片：${attachment.name}`}
      title={attachment.name}
      onClick={onOpen}
    >
      {failed ? (
        <span className="todo-attachment-failed">
          <ImageOff size={18} />
          <span>{attachment.name}</span>
        </span>
      ) : (
        source && (
          <img
            src={source}
            alt={attachment.name}
            loading="lazy"
            decoding="async"
            draggable={false}
            onError={() => setFailed(true)}
          />
        )
      )}
    </button>
  );
}

export function TodoAttachmentLightbox({
  images,
  activeId,
  onSelect,
  onClose,
}: {
  images: readonly TodoAttachment[];
  activeId: string;
  onSelect(id: string): void;
  onClose(): void;
}) {
  const index = Math.max(
    0,
    images.findIndex((item) => item.id === activeId),
  );
  const current = images[index];
  const closeRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    closeRef.current?.focus();
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      } else if (event.key === "ArrowLeft" && images.length > 1) {
        event.preventDefault();
        onSelect(images[(index - 1 + images.length) % images.length]!.id);
      } else if (event.key === "ArrowRight" && images.length > 1) {
        event.preventDefault();
        onSelect(images[(index + 1) % images.length]!.id);
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      previous?.focus();
    };
  }, [images, index, onClose, onSelect]);

  if (!current) return null;

  const fullUrl = fullInlineUrl(current);

  return createPortal(
    <div
      className="todo-lightbox"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      {images.length > 1 && (
        <button
          type="button"
          className="todo-lightbox-nav is-prev"
          aria-label="上一张"
          onClick={() => onSelect(images[(index - 1 + images.length) % images.length]!.id)}
        >
          <ChevronLeft size={20} />
        </button>
      )}
      <div
        className="todo-lightbox-frame"
        role="dialog"
        aria-modal="true"
        aria-label={`查看图片：${current.name}`}
      >
        <div className="todo-lightbox-stage">
          <img
            className="todo-lightbox-img"
            src={fullUrl}
            alt={current.name}
            draggable={false}
          />
        </div>
        <div className="todo-lightbox-bar">
          {images.length > 1 && (
            <span className="todo-lightbox-count">
              {index + 1} / {images.length}
            </span>
          )}
          <a
            className="todo-lightbox-action"
            href={fullUrl}
            target="_blank"
            rel="noopener noreferrer"
          >
            <ExternalLink size={14} />
            <span>查看原图</span>
          </a>
          <button
            type="button"
            className="todo-lightbox-action"
            aria-label="下载图片"
            title="下载图片"
            onClick={() => void downloadAttachment(current)}
          >
            <Download size={14} />
            <span>下载</span>
          </button>
          <button
            ref={closeRef}
            type="button"
            className="todo-lightbox-action todo-lightbox-close"
            aria-label="关闭预览"
            title="关闭预览"
            onClick={onClose}
          >
            <X size={16} />
          </button>
        </div>
      </div>
      {images.length > 1 && (
        <button
          type="button"
          className="todo-lightbox-nav is-next"
          aria-label="下一张"
          onClick={() => onSelect(images[(index + 1) % images.length]!.id)}
        >
          <ChevronRight size={20} />
        </button>
      )}
    </div>,
    portalRoot(),
  );
}

export function TodoAttachmentsSection({
  attachments,
  onOpenImage,
}: {
  attachments: readonly TodoAttachment[];
  onOpenImage(id: string): void;
}) {
  if (!attachments.length) return null;
  const images = attachments.filter(isImageAttachment);
  const files = attachments.filter((item) => !isImageAttachment(item));

  return (
    <section className="todo-attachments" aria-label="附件">
      <div className="todo-section-title">
        <h3>{files.length ? "附件" : "图片附件"}</h3>
        <span>{attachments.length}</span>
      </div>
      {images.length > 0 && (
        <div className="todo-attachment-grid">
          {images.map((attachment) => (
            <TodoAttachmentThumb
              key={attachment.id}
              attachment={attachment}
              onOpen={() => onOpenImage(attachment.id)}
            />
          ))}
        </div>
      )}
      {files.length > 0 && (
        <div className="todo-attachment-files">
          {files.map((attachment) => (
            <a
              key={attachment.id}
              className="todo-attachment-file"
              href={attachment.url}
              target="_blank"
              rel="noopener noreferrer"
            >
              <FileText size={14} />
              <span>{attachment.name}</span>
            </a>
          ))}
        </div>
      )}
    </section>
  );
}
