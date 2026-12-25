import { userErrorText } from "../../lib/http-errors";
import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import { ChevronLeft, ChevronRight, Copy, Download, Loader2, Trash2, X } from "lucide-react";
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
  /** Shown beside the counter when there is more than one image. */
  caption?: string;
  deleteLabel?: string;
  onDelete?: () => void | Promise<void>;
  onDownload?: () => void | Promise<void>;
}

const MENU_WIDTH = 176;
const SWIPE_THRESHOLD = 48;
const LONG_PRESS_MS = 400;
const MOBILE_SHEET_BREAKPOINT = 720;

interface LightboxMenuState {
  mode: "sheet" | "popover";
  x: number;
  y: number;
}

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
  // The caption can change while the picture stays, such as 现在 once a rework starts.
  const caption = (current?.key ? initialGallery.find((item) => item.key === current.key) : undefined)?.caption ?? current?.caption;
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
  const dismissGuard = useRef(0);

  const [deleting, setDeleting] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [copying, setCopying] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [menu, setMenu] = useState<LightboxMenuState>();

  close.current = onClose;
  deletingRef.current = deleting;
  menuOpenRef.current = !!menu;

  const canCopy = !isVideo && !!resolvedSrc;
  const hasImageMenuActions = !isVideo && (canCopy || !!currentDownload || !!currentDelete);

  const goPrev = useCallback(() => {
    if (deletingRef.current) return;
    setMenu(undefined);
    setError("");
    setIndex((currentIdx) => Math.max(0, currentIdx - 1));
  }, []);

  const goNext = useCallback(() => {
    if (deletingRef.current) return;
    setMenu(undefined);
    setError("");
    setIndex((currentIdx) => Math.min(gallery.length - 1, currentIdx + 1));
  }, [gallery.length]);

  const copy = useCallback(async () => {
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
      setNotice("已复制图片");
    } catch (failure) {
      setError(userErrorText(failure, "复制图片失败，请重试"));
    } finally {
      setCopying(false);
    }
  }, [isVideo, copying, deleting, resolvedSrc, current?.copyUrl, current?.url, current?.localFile, currentName]);

  const goPrevRef = useRef(goPrev);
  const goNextRef = useRef(goNext);
  const copyRef = useRef(copy);
  const hasMultipleRef = useRef(hasMultiple);
  const canCopyRef = useRef(canCopy);
  goPrevRef.current = goPrev;
  goNextRef.current = goNext;
  copyRef.current = copy;
  hasMultipleRef.current = hasMultiple;
  canCopyRef.current = canCopy;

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
      if (!menuOpenRef.current && canCopyRef.current && (event.metaKey || event.ctrlKey) && !event.altKey && event.key.toLowerCase() === "c") {
        event.preventDefault();
        void copyRef.current();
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
        const menuButtons = menuOpenRef.current
          ? Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])
          : [];
        const focusables = menuButtons.length > 0
          ? menuButtons
          : [
            prevButton.current,
            nextButton.current,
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
    if (!menu) return;
    const frame = requestAnimationFrame(() => menuRef.current?.querySelector<HTMLButtonElement>("button")?.focus());
    const dismiss = (event: Event) => {
      if (event.target instanceof Node && menuRef.current?.contains(event.target)) return;
      dismissGuard.current = Date.now() + 300;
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

  const openMenu = (x: number, y: number, mode: "sheet" | "popover", guard = false) => {
    if (isVideo || !hasImageMenuActions) return;
    if (guard || menuGuard.current > Date.now()) menuGuard.current = Date.now() + 450;
    dismissGuard.current = Date.now() + 450;
    setMenu({ mode, x, y });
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

  const isTargetInsideFrame = (target: EventTarget | null) =>
    target instanceof Node && !!frameRef.current?.contains(target);

  const handlePointerDown = (event: ReactPointerEvent<HTMLElement>) => {
    if (isVideo || menuOpenRef.current) return;
    const isTouch = event.pointerType !== "mouse";
    if (isTouch) {
      swipe.current = { id: event.pointerId, x: event.clientX, y: event.clientY };
    } else if (event.button !== 0) {
      return;
    }
    clearLongPress();
    if (!hasImageMenuActions || !isTargetInsideFrame(event.target)) return;
    const x = event.clientX;
    const y = event.clientY;
    const mode: "sheet" | "popover" = isTouch || window.innerWidth <= MOBILE_SHEET_BREAKPOINT ? "sheet" : "popover";
    longPress.current = {
      timer: window.setTimeout(() => {
        longPress.current = undefined;
        swipe.current = undefined;
        openMenu(x, y, mode, true);
      }, LONG_PRESS_MS),
      x,
      y,
    };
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
      dismissGuard.current = Date.now() + 300;
      if (dx < 0 && hasNext) goNext();
      else if (dx > 0 && hasPrev) goPrev();
    }
  };

  const handlePointerCancel = () => {
    clearLongPress();
    swipe.current = undefined;
  };

  const menuItemCount = (canCopy ? 1 : 0) + (currentDownload ? 1 : 0) + (currentDelete ? 1 : 0);
  const menuHeight = menuItemCount * 44 + 12;
  const menuPosition = menu?.mode === "popover" && menuItemCount > 0
    ? imageMenuPosition(menu.x, menu.y, MENU_WIDTH, menuHeight, window.innerWidth, window.innerHeight)
    : undefined;
  const busyText = deleting ? "正在删除…" : downloading ? "正在下载…" : copying ? "正在复制…" : "";
  const statusText = busyText || notice;
  const root = portalRoot();

  return createPortal(
    <div
      className={`image-lightbox${hasMultiple ? " has-pager" : ""}`}
      onMouseDown={(event) => {
        if (!deleting && !menuOpenRef.current && Date.now() >= dismissGuard.current && event.target === event.currentTarget) onClose();
      }}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerCancel}
    >
      <div className="image-lightbox-topbar">
        {isVideo && currentDownload && (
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
        {isVideo && currentDelete && (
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
        <button
          ref={button}
          type="button"
          className="image-lightbox-close"
          aria-label={closeLabel}
          title={closeLabel}
          disabled={deleting}
          onClick={onClose}
        >
          <X size={19}/>
        </button>
      </div>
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
                  const mode: "sheet" | "popover" = window.innerWidth <= MOBILE_SHEET_BREAKPOINT ? "sheet" : "popover";
                  openMenu(event.clientX, event.clientY, mode);
                }}
              />
            )
            : <div className="image-lightbox-loading" role="status" aria-label="正在加载图片"><Loader2 size={24}/></div>}
      </div>
      {hasMultiple && (
        <div className="image-lightbox-pager" role="group" aria-label="切换图片">
          <button
            ref={prevButton}
            type="button"
            className="image-lightbox-nav is-prev"
            aria-label="上一张"
            title="上一张 (←)"
            disabled={!hasPrev || deleting}
            onClick={goPrev}
          >
            <ChevronLeft size={18}/>
          </button>
          <span className="image-lightbox-counter" aria-live="polite">{caption ? <b>{caption}</b> : null}{safeIndex + 1} / {gallery.length}</span>
          <button
            ref={nextButton}
            type="button"
            className="image-lightbox-nav is-next"
            aria-label="下一张"
            title="下一张 (→)"
            disabled={!hasNext || deleting}
            onClick={goNext}
          >
            <ChevronRight size={18}/>
          </button>
        </div>
      )}
      {menu?.mode === "popover" && menuPosition ? createPortal(
        <div
          ref={menuRef}
          className="image-context-menu"
          role="menu"
          aria-label="图片操作"
          style={{ left: menuPosition.left, top: menuPosition.top }}
          onContextMenu={(event) => event.preventDefault()}
        >
          {canCopy && (
            <button
              type="button"
              role="menuitem"
              className="image-lightbox-copy"
              disabled={copying || deleting}
              onClick={() => { if (Date.now() >= menuGuard.current) void copy(); }}
            >
              <Copy size={15}/>复制图片
            </button>
          )}
          {currentDownload && (
            <button
              type="button"
              role="menuitem"
              className="image-lightbox-download"
              disabled={downloading || deleting}
              onClick={() => { if (Date.now() >= menuGuard.current) void download(); }}
            >
              <Download size={15}/>{downloadLabel}
            </button>
          )}
          {currentDelete && (
            <button
              type="button"
              role="menuitem"
              className="image-lightbox-delete is-destructive"
              disabled={deleting}
              onClick={() => { if (Date.now() >= menuGuard.current) void remove(); }}
            >
              <Trash2 size={15}/>{resolvedDeleteLabel}
            </button>
          )}
        </div>,
        root,
      ) : null}
      {menu?.mode === "sheet" && menuItemCount > 0 ? createPortal(
        <div
          className="image-lightbox-sheet-backdrop"
          onClick={() => { if (Date.now() >= menuGuard.current) setMenu(undefined); }}
        >
          <div
            ref={menuRef}
            className="image-lightbox-sheet"
            role="menu"
            aria-label="图片操作"
            onClick={(event) => event.stopPropagation()}
            onContextMenu={(event) => event.preventDefault()}
          >
            <div className="image-lightbox-sheet-group">
              {canCopy && (
                <button
                  type="button"
                  role="menuitem"
                  className="image-lightbox-copy"
                  disabled={copying || deleting}
                  onClick={() => { if (Date.now() >= menuGuard.current) void copy(); }}
                >
                  <Copy size={17}/>复制图片
                </button>
              )}
              {currentDownload && (
                <button
                  type="button"
                  role="menuitem"
                  className="image-lightbox-download"
                  disabled={downloading || deleting}
                  onClick={() => { if (Date.now() >= menuGuard.current) void download(); }}
                >
                  <Download size={17}/>{downloadLabel}
                </button>
              )}
              {currentDelete && (
                <button
                  type="button"
                  role="menuitem"
                  className="image-lightbox-delete is-destructive"
                  disabled={deleting}
                  onClick={() => { if (Date.now() >= menuGuard.current) void remove(); }}
                >
                  <Trash2 size={17}/>{resolvedDeleteLabel}
                </button>
              )}
            </div>
            <button
              type="button"
              className="image-lightbox-sheet-cancel"
              onClick={() => { if (Date.now() >= menuGuard.current) setMenu(undefined); }}
            >
              取消
            </button>
          </div>
        </div>,
        root,
      ) : null}
      {error ? <p className={`image-lightbox-error${hasMultiple ? " has-pager" : ""}`} role="alert">{error}</p> : null}
      {!error && statusText ? <div className={`image-notice${hasMultiple ? " has-pager" : ""}`} role="status" aria-live="polite">{statusText}</div> : null}
    </div>,
    root,
  );
}
