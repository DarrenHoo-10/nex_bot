import { userErrorText } from "../../lib/http-errors";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Download, Loader2, Trash2, X } from "lucide-react";

function portalRoot(): HTMLElement {
  return document.querySelector<HTMLElement>(".rk-workspace") ?? document.body;
}

export function ImageLightbox({ src, alt, kind = "image", deleteLabel, onClose, onDelete, onDownload }: {
  src: string;
  alt: string;
  kind?: "image" | "video";
  deleteLabel?: string;
  onClose: () => void;
  onDelete?: () => void | Promise<void>;
  onDownload?: () => void | Promise<void>;
}) {
  const isVideo = kind === "video";
  const resolvedDeleteLabel = deleteLabel ?? (isVideo ? "删除视频" : "删除图片");
  const downloadLabel = isVideo ? "下载视频" : "下载图片";
  const closeLabel = isVideo ? "关闭视频预览" : "关闭图片预览";
  const button = useRef<HTMLButtonElement>(null);
  const downloadButton = useRef<HTMLButtonElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);
  const close = useRef(onClose);
  const deletingRef = useRef(false);
  const [deleting, setDeleting] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [error, setError] = useState("");
  close.current = onClose;
  deletingRef.current = deleting;

  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    button.current?.focus();
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        if (!deletingRef.current) close.current();
        return;
      }
      if (event.key === "Tab") {
        const focusables = [downloadButton.current, deleteButton.current, button.current].filter((el): el is HTMLButtonElement => !!el && !el.disabled);
        if (!focusables.length) return;
        event.preventDefault();
        const current = focusables.indexOf(document.activeElement as HTMLButtonElement);
        const next = focusables[(current + (event.shiftKey ? -1 : 1) + focusables.length) % focusables.length];
        next?.focus();
      }
    };
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("keydown", key);
      previous?.focus();
    };
  }, []);

  const remove = async () => {
    if (deleting || !onDelete) return;
    setDeleting(true);
    setError("");
    try {
      await onDelete();
      onClose();
    } catch (failure) {
      setError(userErrorText(failure, "删除失败，请重试"));
      setDeleting(false);
    }
  };

  const download = async () => {
    if (downloading || !onDownload) return;
    setDownloading(true);
    setError("");
    try {
      await onDownload();
    } catch (failure) {
      setError(userErrorText(failure, "下载失败，请重试"));
    } finally {
      setDownloading(false);
    }
  };

  return createPortal(
    <div className="image-lightbox" onMouseDown={(event) => { if (!deleting && event.target === event.currentTarget) onClose(); }}>
      <div className={`image-lightbox-frame ${isVideo ? "is-video" : ""}`} role="dialog" aria-modal="true" aria-label={isVideo ? `播放视频：${alt}` : `查看图片：${alt}`}>
        {isVideo
          ? <video className="image-lightbox-video" src={src} controls autoPlay playsInline preload="metadata" aria-label={alt}/>
          : <img src={src} alt={alt} draggable={false} onContextMenu={(event) => event.preventDefault()}/>}
        <div className="image-lightbox-actions">
          {onDownload && <button ref={downloadButton} type="button" className="image-lightbox-download" aria-label={downloadLabel} title={downloadLabel} disabled={downloading || deleting} onClick={() => void download()}>
            {downloading ? <Loader2 size={17}/> : <Download size={17}/>}
          </button>}
          {onDelete && <button ref={deleteButton} type="button" className="image-lightbox-delete" aria-label={resolvedDeleteLabel} title={resolvedDeleteLabel} disabled={deleting} onClick={() => void remove()}>
            {deleting ? <Loader2 size={17}/> : <Trash2 size={17}/>}
          </button>}
          <button ref={button} type="button" aria-label={closeLabel} title={closeLabel} onClick={onClose}><X size={19}/></button>
        </div>
      </div>
      {error ? <p className="image-lightbox-error" role="alert">{error}</p> : null}
    </div>,
    portalRoot(),
  );
}
