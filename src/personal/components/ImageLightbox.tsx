import { userErrorText } from "../../lib/http-errors";
import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronLeft, ChevronRight, Copy, Download, Loader2, Trash2, X } from "lucide-react";
import { copyImageToClipboard, downloadMediaUrl } from "../image-clipboard";
import { imageMenuPosition } from "../message-media";
import { usePersistentPreview } from "../use-persistent-preview";

export interface LightboxImageItem {
  key?: string;
  /** Direct image src (blob:, data:, or URL). If omitted, `previewUrl` is loaded via `usePersistentPreview`. */
  src?: string;
  /** Preview URL loaded through the persistent preview cache when `src` is not yet resolved. */
  previewUrl?: string;
  /** Download URL for saving the original image. */
  url?: string;
  /** Original image URL with real image MIME for clipboard copy. */
  copyUrl?: string;
  /** Local file for outgoing drafts. */
  localFile?: File;
  name?: string;
  alt: string;
  deleteLabel?: string;
  onDelete?: () => void | Promise<void>;
  onDownload?: () => void | Promise<void>;
}

const MENU_WIDTH = 176;
const SWIPE_THRESHOLD = 48;

function portalRoot(): HTMLElement {
  return document.querySelector<HTMLElement>(".rk-workspace") ?? document.body;
}

function clampIndex(value: number, length: number): number {
  if (length <= 0) return 0;
  return Math.max(0, Math.min(value, length - 1));
}

export function ImageLightbox({
  src,
  alt,
  kind = "image",
  url,
  copyUrl,
  localFile,
  name,
  deleteLabel,
  items,
  initialIndex = 0,
  onClose,
  onDelete,
  onDownload,
}: {
  src?: string;
  alt?: string;
  kind?: "image" | "video";
  url?: string;
  copyUrl?: string;
  localFile?: File;
  name?: string;
  deleteLabel?: string;
  items?: readonly LightboxImageItem[];
  initialIndex?: number;
  onClose: () => void;
  onDelete?: () => void | Promise<void>;
  onDownload?: () => void | Promise<void>;
}) {
  const isVideo = kind === "video";
  const initialGallery = useMemo<LightboxImageItem[]>(() => {
    if (!isVideo && items?.length) return [...items];
    return [{
      src: src ?? "",
      alt: alt ?? (isVideo ? "视频" : "图片"),
      url,
      copyUrl,
      localFile,
      name,
      deleteLabel,
      onDelete,
      onDownload,
    }];
  }, [isVideo, items, src, alt, url, copyUrl, localFile, name, deleteLabel, onDelete, onDownload]);

  const gallerySignature = initialGallery
    .map((item, idx) => item.key ?? item.src ?? item.previewUrl ?? String(idx))
    .join("\0");
  const initialGalleryRef = useRef(initialGallery);
  initialGalleryRef.current = initialGallery;

  const [gallery, setGallery] = useState<LightboxImageItem[]>(initialGallery);
  const [index, setIndex] = useState(() => clampIndex(initialIndex, initialGallery.length));

  useEffect(() => {
    const next = initialGalleryRef.current;
    setGallery(next);
    setIndex(clampIndex(initialIndex, next.length));
  }, [gallerySignature, initialIndex]);

  const safeIndex = clampIndex(index, gallery.length);
  const current = gallery[safeIndex] ?? initialGallery[0];
  const hasMultiple = !isVideo && gallery.length > 1;
  const hasPrev = hasMultiple && safeIndex > 0;
  const hasNext = hasMultiple && safeIndex < gallery.length - 1;

  const frameRef = useRef<HTMLDivElement>(null);
  const cachedSrc = usePersistentPreview(
    !isVideo && !current?.src ? (current?.previewUrl ?? "") : "",
    frameRef,
    !isVideo && !current?.src ? current?.localFile : undefined,
  );
  const resolvedSrc = current?.src || cachedSrc || "";
  const currentAlt = current?.alt || (isVideo ? "视频" : "图片");
  const currentDelete = current?.onDelete;
  const currentDownloadUrl = current?.url;
  const currentName = current?.name || currentAlt;
  const currentDownload = current?.onDownload ?? (
    currentDownloadUrl ? () => downloadMediaUrl(currentDownloadUrl, currentName) : undefined
  );

  const resolvedDeleteLabel = current?.deleteLabel ?? deleteLabel ?? (isVideo ? "删除视频" : "删除图片");
  const downloadLabel = isVideo ? "下载视频" : "下载图片";
  const closeLabel = isVideo ? "关闭视频预览" : "关闭图片预览";

  const button = useRef<HTMLButtonElement>(null);
  const copyButton = useRef<HTMLButtonElement>(null);
  const downloadButton = useRef<HTMLButtonElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);
  const prevButton = useRef<HTMLButtonElement>(null);
  const nextButton = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  const deletingRef = useRef(false);
  const menuOpenRef = useRef(false);
  const longPress = useRef<{ timer: number; x: number; y: number } | undefined>(undefined);
  const swipe = useRef<{ id: number; x: number; y: number } | undefined>(undefined);
  const menuGuard = useRef(0);

  const [deleting, setDeleting] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [copying, setCopying] = useState(false);
  const [copied, setCopied] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [menu, setMenu] = useState<{ x: number; y: number }>();

  close.current = onClose;
  deletingRef.current = deleting;
  menuOpenRef.current = !!menu;

  const goPrev = useCallback(() => {
    if (deletingRef.current) return;
    setMenu(undefined);
    setError("");
    setCopied(false);
    setIndex((currentIdx) => Math.max(0, currentIdx - 1));
  }, []);

  const goNext = useCallback(() => {
    if (deletingRef.current) return;
    setMenu(undefined);
    setError("");
    setCopied(false);
    setIndex((currentIdx) => Math.min(gallery.length - 1, currentIdx + 1));
  }, [gallery.length]);

  const goPrevRef = useRef(goPrev);
  const goNextRef = useRef(goNext);
  const hasMultipleRef = useRef(hasMultiple);
  goPrevRef.current = goPrev;
  goNextRef.current = goNext;
  hasMultipleRef.current = hasMultiple;

  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    button.current?.focus();
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        if (menuOpenRef.current) {
          setMenu(undefined);
          return;
        }
        if (!deletingRef.current) close.current();
        return;
      }
      if (!menuOpenRef.current && hasMultipleRef.current && event.key === "ArrowLeft") {
        event.preventDefault();
        goPrevRef.current();
        return;
      }
      if (!menuOpenRef.current && hasMultipleRef.current && event.key === "ArrowRight") {
        event.preventDefault();
        goNextRef.current();
        return;
      }
      if (event.key === "Tab") {
        const focusables = [
          prevButton.current,
          nextButton.current,
          copyButton.current,
          downloadButton.current,
          deleteButton.current,
          button.current,
        ].filter((el): el is HTMLButtonElement => !!el && !el.disabled);
        if (!focusables.length) return;
        event.preventDefault();
        const currentEl = focusables.indexOf(document.activeElement as HTMLButtonElement);
        const next = focusables[(currentEl + (event.shiftKey ? -1 : 1) + focusables.length) % focusables.length];
        next?.focus();
      }
    };
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("keydown", key);
      previous?.focus();
    };
  }, []);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(""), 2200);
    return () => window.clearTimeout(timer);
  }, [notice]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1800);
    return () => window.clearTimeout(timer);
  }, [copied]);

  useEffect(() => {
    if (!menu) return;
    const frame = requestAnimationFrame(() => menuRef.current?.querySelector<HTMLButtonElement>("button")?.focus());
    const dismiss = (event: Event) => {
      if (event.target instanceof Node && menuRef.current?.contains(event.target)) return;
      setMenu(undefined);
    };
    document.addEventListener("pointerdown", dismiss, true);
    window.addEventListener("resize", dismiss);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("pointerdown", dismiss, true);
      window.removeEventListener("resize", dismiss);
    };
  }, [menu]);

  useEffect(() => {
    return () => {
      if (longPress.current) window.clearTimeout(longPress.current.timer);
    };
  }, []);

  const clearLongPress = () => {
    if (!longPress.current) return;
    window.clearTimeout(longPress.current.timer);
    longPress.current = undefined;
  };

  const openMenu = (x: number, y: number, guard = false) => {
    if (isVideo) return;
    if (guard || menuGuard.current > Date.now()) menuGuard.current = Date.now() + 450;
    setMenu({ x, y });
  };

  const copy = async () => {
    if (isVideo || copying || deleting || !resolvedSrc) return;
    setMenu(undefined);
    setCopying(true);
    setError("");
    try {
      await copyImageToClipboard({
        src: resolvedSrc,
        copyUrl: current?.copyUrl,
        url: current?.url,
        localFile: current?.localFile,
        name: currentName,
      });
      setCopied(true);
      setNotice("已复制图片");
    } catch (failure) {
      setError(userErrorText(failure, "复制图片失败，请重试"));
    } finally {
      setCopying(false);
    }
  };

  const download = async () => {
    if (downloading || deleting || !currentDownload) return;
    setMenu(undefined);
    setDownloading(true);
    setError("");
    try {
      await currentDownload();
    } catch (failure) {
      setError(userErrorText(failure, "下载失败，请重试"));
    } finally {
      setDownloading(false);
    }
  };

  const remove = async () => {
    if (deleting || !currentDelete) return;
    setMenu(undefined);
    setDeleting(true);
    setError("");
    try {
      await currentDelete();
      if (gallery.length <= 1) {
        onClose();
        return;
      }
      const nextGallery = gallery.filter((_, itemIndex) => itemIndex !== safeIndex);
      setGallery(nextGallery);
      setIndex(clampIndex(safeIndex, nextGallery.length));
      setDeleting(false);
    } catch (failure) {
      setError(userErrorText(failure, "删除失败，请重试"));
      setDeleting(false);
    }
  };

  const handlePointerDown = (event: ReactPointerEvent<HTMLElement>) => {
    if (isVideo || event.pointerType === "mouse") return;
    swipe.current = { id: event.pointerId, x: event.clientX, y: event.clientY };
    clearLongPress();
    if (resolvedSrc || currentDownload) {
      longPress.current = {
        timer: window.setTimeout(() => {
          longPress.current = undefined;
          swipe.current = undefined;
          openMenu(event.clientX, event.clientY, true);
        }, 480),
        x: event.clientX,
        y: event.clientY,
      };
    }
  };

  const handlePointerMove = (event: ReactPointerEvent<HTMLElement>) => {
    const press = longPress.current;
    if (press && Math.hypot(event.clientX - press.x, event.clientY - press.y) > 10) {
      clearLongPress();
    }
  };

  const handlePointerUp = (event: ReactPointerEvent<HTMLElement>) => {
    clearLongPress();
    const start = swipe.current;
    swipe.current = undefined;
    if (!start || start.id !== event.pointerId || !hasMultiple || menuOpenRef.current) return;
    const dx = event.clientX - start.x;
    const dy = event.clientY - start.y;
    if (Math.abs(dx) >= SWIPE_THRESHOLD && Math.abs(dx) > Math.abs(dy) * 1.2) {
      if (dx < 0 && hasNext) goNext();
      else if (dx > 0 && hasPrev) goPrev();
    }
  };

  const handlePointerCancel = () => {
    clearLongPress();
    swipe.current = undefined;
  };

  const canCopy = !isVideo && !!resolvedSrc;
  const menuItemCount = (canCopy ? 1 : 0) + (currentDownload ? 1 : 0);
  const menuHeight = menuItemCount > 1 ? 96 : 52;
  const menuPosition = menu && menuItemCount > 0
    ? imageMenuPosition(menu.x, menu.y, MENU_WIDTH, menuHeight, window.innerWidth, window.innerHeight)
    : undefined;
  const root = portalRoot();

  return createPortal(
    <div
      className="image-lightbox"
      onMouseDown={(event) => { if (!deleting && event.target === event.currentTarget) onClose(); }}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerCancel}
    >
      {hasMultiple && (
        <button
          ref={prevButton}
          type="button"
          className="image-lightbox-nav is-prev"
          aria-label="上一张"
          title="上一张 (←)"
          disabled={!hasPrev || deleting}
          onClick={goPrev}
        >
          <ChevronLeft size={24}/>
        </button>
      )}
      <div
        ref={frameRef}
        className={`image-lightbox-frame ${isVideo ? "is-video" : ""}`}
        role="dialog"
        aria-modal="true"
        aria-label={isVideo ? `播放视频：${currentAlt}` : `查看图片：${currentAlt}`}
      >
        {isVideo
          ? <video className="image-lightbox-video" src={resolvedSrc} controls autoPlay playsInline preload="metadata" aria-label={currentAlt}/>
          : resolvedSrc
            ? (
              <img
                src={resolvedSrc}
                alt={currentAlt}
                draggable={false}
                onContextMenu={(event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  openMenu(event.clientX, event.clientY);
                }}
              />
            )
            : <div className="image-lightbox-loading" role="status" aria-label="正在加载图片"><Loader2 size={24}/></div>}
        <div className="image-lightbox-actions">
          {!isVideo && (
            <button
              ref={copyButton}
              type="button"
              className="image-lightbox-copy"
              data-busy={copying ? "1" : undefined}
              aria-label="复制图片"
              title={copied ? "已复制" : "复制图片"}
              disabled={!canCopy || copying || deleting}
              onClick={() => void copy()}
            >
              {copying ? <Loader2 size={17}/> : copied ? <Check size={17}/> : <Copy size={17}/>}
            </button>
          )}
          {currentDownload && (
            <button
              ref={downloadButton}
              type="button"
              className="image-lightbox-download"
              data-busy={downloading ? "1" : undefined}
              aria-label={downloadLabel}
              title={downloadLabel}
              disabled={downloading || deleting}
              onClick={() => void download()}
            >
              {downloading ? <Loader2 size={17}/> : <Download size={17}/>}
            </button>
          )}
          {currentDelete && (
            <button
              ref={deleteButton}
              type="button"
              className="image-lightbox-delete"
              data-busy={deleting ? "1" : undefined}
              aria-label={resolvedDeleteLabel}
              title={resolvedDeleteLabel}
              disabled={deleting}
              onClick={() => void remove()}
            >
              {deleting ? <Loader2 size={17}/> : <Trash2 size={17}/>}
            </button>
          )}
          <button ref={button} type="button" aria-label={closeLabel} title={closeLabel} onClick={onClose}><X size={19}/></button>
        </div>
      </div>
      {hasMultiple && (
        <button
          ref={nextButton}
          type="button"
          className="image-lightbox-nav is-next"
          aria-label="下一张"
          title="下一张 (→)"
          disabled={!hasNext || deleting}
          onClick={goNext}
        >
          <ChevronRight size={24}/>
        </button>
      )}
      {hasMultiple && (
        <div className="image-lightbox-counter" aria-live="polite">{safeIndex + 1} / {gallery.length}</div>
      )}
      {menu && menuPosition ? createPortal(
        <div
          ref={menuRef}
          className="image-context-menu"
          role="menu"
          aria-label="图片操作"
          style={{ left: menuPosition.left, top: menuPosition.top }}
          onContextMenu={(event) => event.preventDefault()}
        >
          {canCopy && (
            <button type="button" role="menuitem" onClick={() => { if (Date.now() >= menuGuard.current) void copy(); }}>
              <Copy size={15}/>复制图片
            </button>
          )}
          {currentDownload && (
            <button type="button" role="menuitem" onClick={() => { if (Date.now() >= menuGuard.current) void download(); }}>
              <Download size={15}/>下载图片
            </button>
          )}
        </div>,
        root,
      ) : null}
      {error ? <p className="image-lightbox-error" role="alert">{error}</p> : null}
      {!error && notice ? <div className="image-notice" role="status" aria-live="polite">{notice}</div> : null}
    </div>,
    root,
  );
}
