import { createContext, useContext, useEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type RefObject } from "react";
import { createPortal } from "react-dom";
import { Copy, Download, Film, ImageOff, Loader2, Play } from "lucide-react";
import { copyImageToClipboard, downloadMediaUrl } from "../image-clipboard";
import { usePreviewSource } from "../use-persistent-preview";
import { imageCopyUrl, imageMenuPosition, type MessageImage } from "../message-media";
import { ImageLightbox, type LightboxImageItem } from "./ImageLightbox";

const MENU_WIDTH = 176;
const SINGLE_MENU_HEIGHT = 52;
const DOUBLE_MENU_HEIGHT = 96;

export interface ImageGalleryTarget {
  messageKey?: string;
  image: MessageImage;
  source?: string;
}

export interface ImageGalleryController {
  openImage(target: ImageGalleryTarget): void;
}

export const ImageGalleryContext = createContext<ImageGalleryController | null>(null);

export function toLightboxImageItem(
  image: MessageImage,
  options?: { key?: string; src?: string; onDelete?: () => void | Promise<void> },
): LightboxImageItem {
  return {
    key: options?.key ?? image.id,
    src: options?.src,
    previewUrl: image.previewUrl,
    url: image.url || undefined,
    copyUrl: imageCopyUrl(image) || undefined,
    localFile: image.localFile,
    name: image.name,
    alt: image.alt,
    deleteLabel: "删除图片",
    onDelete: options?.onDelete,
  };
}

function portalRoot(): HTMLElement {
  return document.querySelector<HTMLElement>(".rk-workspace") ?? document.body;
}

async function downloadImage(image: MessageImage): Promise<void> {
  await downloadMediaUrl(image.url, image.name);
}

/** Android WebView intercepts authenticated attachment previews, so every
 * client can use the same same-origin `?preview=1` URL. */
function useMessageImage(image: MessageImage, tile: RefObject<HTMLButtonElement | null>) {
  const { source, local } = usePreviewSource(image.previewUrl, tile, image.localFile);
  const [failed, setFailed] = useState(false);

  useEffect(() => { setFailed(false); }, [source]);

  return { source, local, failed, setFailed };
}

function MessageImageTile({
  image,
  fitImage,
  onOpen,
}: {
  image: MessageImage;
  fitImage: boolean;
  onOpen: (source: string) => void;
}) {
  const tile = useRef<HTMLButtonElement>(null);
  const { source, local, failed, setFailed } = useMessageImage(image, tile);
  const [dimensions, setDimensions] = useState<{ source: string; ratio: number }>();
  const ratio = !failed && dimensions?.source === source ? dimensions?.ratio : undefined;
  const loading = !local && !failed && (!source || (fitImage && ratio === undefined));
  const menuRef = useRef<HTMLDivElement>(null);
  const longPress = useRef<{ timer: number; x: number; y: number } | undefined>(undefined);
  const suppressClick = useRef(0);
  const menuGuard = useRef(0);
  const noticeTimer = useRef<number | undefined>(undefined);
  const [menu, setMenu] = useState<{ x: number; y: number }>();
  const [notice, setNotice] = useState("");
  const root = portalRoot();

  const canCopy = !failed && !!(source || image.localFile || image.url || image.previewUrl);
  const canDownload = !!image.url;
  const hasMenu = canCopy || canDownload;

  useEffect(() => {
    const clear = () => {
      if (longPress.current) {
        window.clearTimeout(longPress.current.timer);
        longPress.current = undefined;
      }
    };
    clear();
    return clear;
  }, [image.id]);

  useEffect(() => {
    if (!notice) return;
    if (noticeTimer.current) window.clearTimeout(noticeTimer.current);
    noticeTimer.current = window.setTimeout(() => setNotice(""), 2200);
    return () => {
      if (noticeTimer.current) window.clearTimeout(noticeTimer.current);
    };
  }, [notice]);

  useEffect(() => {
    if (!menu) return;
    const frame = requestAnimationFrame(() => menuRef.current?.querySelector<HTMLButtonElement>("button")?.focus());
    const dismiss = (event: Event) => {
      if (event.target instanceof Node && menuRef.current?.contains(event.target)) return;
      setMenu(undefined);
    };
    const key = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setMenu(undefined);
      tile.current?.focus();
    };
    document.addEventListener("pointerdown", dismiss, true);
    window.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    document.addEventListener("keydown", key);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("pointerdown", dismiss, true);
      window.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
      document.removeEventListener("keydown", key);
    };
  }, [menu]);

  const openMenu = (x: number, y: number, guard = false) => {
    if (!hasMenu) return;
    if (guard || menuGuard.current > Date.now()) menuGuard.current = Date.now() + 450;
    setMenu({ x, y });
  };
  const openViewer = () => {
    setMenu(undefined);
    if (!failed && source) onOpen(source);
  };
  const startNotice = (value: string) => setNotice(value);

  const copy = async () => {
    setMenu(undefined);
    try {
      await copyImageToClipboard({
        src: source || undefined,
        copyUrl: imageCopyUrl(image) || undefined,
        url: image.url || undefined,
        localFile: image.localFile,
        name: image.name,
      });
      startNotice("已复制图片");
    } catch {
      startNotice("复制失败，请重试");
    }
  };

  const download = async () => {
    setMenu(undefined);
    try {
      await downloadImage(image);
    } catch {
      startNotice("下载失败，请重试");
    }
  };

  const clearLongPress = () => {
    if (!longPress.current) return;
    window.clearTimeout(longPress.current.timer);
    longPress.current = undefined;
  };
  const pointerUp = () => {
    // A long press can make a menu button appear under the finger; the release
    // still produces one synthetic click. Keep that click from acting.
    if (suppressClick.current > Date.now()) menuGuard.current = Date.now() + 600;
    clearLongPress();
  };
  const pointerDown = (event: ReactPointerEvent<HTMLButtonElement>) => {
    if (!hasMenu || event.pointerType === "mouse") return;
    clearLongPress();
    longPress.current = {
      timer: window.setTimeout(() => {
        longPress.current = undefined;
        suppressClick.current = Date.now() + 900;
        openMenu(event.clientX, event.clientY, true);
      }, 480),
      x: event.clientX,
      y: event.clientY,
    };
  };
  const pointerMove = (event: ReactPointerEvent<HTMLButtonElement>) => {
    const press = longPress.current;
    if (!press || Math.hypot(event.clientX - press.x, event.clientY - press.y) <= 10) return;
    clearLongPress();
  };
  const menuHeight = canCopy && canDownload ? DOUBLE_MENU_HEIGHT : SINGLE_MENU_HEIGHT;
  const position = menu ? imageMenuPosition(menu.x, menu.y, MENU_WIDTH, menuHeight, window.innerWidth, window.innerHeight) : undefined;

  return <>
    <button
      ref={tile}
      type="button"
      className={`message-image ${source ? "is-loaded" : ""} ${failed ? "is-failed" : ""} ${ratio !== undefined ? "is-fitted" : ""}`}
      data-local={local || undefined}
      style={ratio !== undefined ? { "--message-image-ratio": ratio } as CSSProperties : undefined}
      aria-label={failed ? `图片无法显示：${image.name}` : loading ? `正在加载图片 ${image.name}` : `查看图片 ${image.name}`}
      aria-busy={loading || undefined}
      title={failed ? image.name : "查看图片"}
      onClick={() => {
        if (Date.now() < suppressClick.current) return;
        openViewer();
      }}
      onContextMenu={(event) => {
        event.preventDefault();
        event.stopPropagation();
        openMenu(event.clientX, event.clientY);
      }}
      onKeyDown={(event) => {
        if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
        event.preventDefault();
        const box = event.currentTarget.getBoundingClientRect();
        openMenu(box.right - 8, box.top + 8);
      }}
      onPointerDown={pointerDown}
      onPointerMove={pointerMove}
      onPointerUp={pointerUp}
      onPointerCancel={clearLongPress}
      onPointerLeave={clearLongPress}
      onDragStart={(event) => event.preventDefault()}
    >
      {failed ? <span className="message-image-failed"><ImageOff size={20}/><span>{image.name}</span></span> : <>
        {source && <img src={source} alt={image.alt} loading={local ? "eager" : "lazy"} decoding="async" draggable={false} onError={() => setFailed(true)}
          onLoad={fitImage ? ({ currentTarget: img }) => {
            if (img.naturalWidth && img.naturalHeight) setDimensions({ source, ratio: img.naturalWidth / img.naturalHeight });
          } : undefined}/>}
        {loading && <span className="message-image-loading" role="status" aria-label="正在加载图片"><Loader2 size={18}/></span>}
      </>}
    </button>

    {menu && position ? createPortal(
      <div ref={menuRef} className="image-context-menu" role="menu" aria-label="图片操作" style={{ left: position.left, top: position.top }} onContextMenu={(event) => event.preventDefault()}>
        {canCopy && <button type="button" role="menuitem" onClick={() => { if (Date.now() >= menuGuard.current) void copy(); }}><Copy size={15}/>复制图片</button>}
        {canDownload && <button type="button" role="menuitem" onClick={() => { if (Date.now() >= menuGuard.current) void download(); }}><Download size={15}/>下载图片</button>}
      </div>, root) : null}

    {notice ? createPortal(<div className="image-notice" role="status" aria-live="polite">{notice}</div>, root) : null}
  </>;
}

function formatVideoDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "";
  const rounded = Math.max(1, Math.round(seconds));
  const hours = Math.floor(rounded / 3600);
  const minutes = Math.floor((rounded % 3600) / 60);
  const secs = rounded % 60;
  if (hours > 0) return `${hours}:${String(minutes).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  return `${minutes}:${String(secs).padStart(2, "0")}`;
}

function MessageVideoTile({ image, fitImage, onDelete }: { image: MessageImage; fitImage: boolean; onDelete?: (image: MessageImage) => Promise<void> }) {
  const tile = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const longPress = useRef<{ timer: number; x: number; y: number } | undefined>(undefined);
  const suppressClick = useRef(0);
  const menuGuard = useRef(0);
  const noticeTimer = useRef<number | undefined>(undefined);
  const [menu, setMenu] = useState<{ x: number; y: number }>();
  const [viewer, setViewer] = useState(false);
  const [notice, setNotice] = useState("");
  const [failed, setFailed] = useState(false);
  const [duration, setDuration] = useState("");
  const [dimensions, setDimensions] = useState<{ source: string; ratio: number }>();
  const ratio = !failed && dimensions?.source === image.previewUrl ? dimensions?.ratio : undefined;
  const root = portalRoot();

  useEffect(() => {
    setFailed(false);
    setDuration("");
    const clear = () => {
      if (longPress.current) {
        window.clearTimeout(longPress.current.timer);
        longPress.current = undefined;
      }
    };
    clear();
    return clear;
  }, [image.id, image.previewUrl]);

  useEffect(() => {
    if (!notice) return;
    if (noticeTimer.current) window.clearTimeout(noticeTimer.current);
    noticeTimer.current = window.setTimeout(() => setNotice(""), 2200);
    return () => {
      if (noticeTimer.current) window.clearTimeout(noticeTimer.current);
    };
  }, [notice]);

  useEffect(() => {
    if (!menu) return;
    const frame = requestAnimationFrame(() => menuRef.current?.querySelector<HTMLButtonElement>("button")?.focus());
    const dismiss = (event: Event) => {
      if (event.target instanceof Node && menuRef.current?.contains(event.target)) return;
      setMenu(undefined);
    };
    const key = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setMenu(undefined);
      tile.current?.focus();
    };
    document.addEventListener("pointerdown", dismiss, true);
    window.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    document.addEventListener("keydown", key);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("pointerdown", dismiss, true);
      window.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
      document.removeEventListener("keydown", key);
    };
  }, [menu]);

  const openMenu = (x: number, y: number, guard = false) => {
    if (!image.url) return;
    if (guard || menuGuard.current > Date.now()) menuGuard.current = Date.now() + 450;
    setMenu({ x, y });
  };
  const closeViewer = () => setViewer(false);

  const download = async () => {
    setMenu(undefined);
    try {
      await downloadImage(image);
    } catch {
      setNotice("下载失败，请重试");
    }
  };

  const openViewer = () => {
    setMenu(undefined);
    if (failed) {
      if (image.url) void download();
      return;
    }
    setViewer(true);
  };

  const clearLongPress = () => {
    if (!longPress.current) return;
    window.clearTimeout(longPress.current.timer);
    longPress.current = undefined;
  };
  const pointerUp = () => {
    if (suppressClick.current > Date.now()) menuGuard.current = Date.now() + 600;
    clearLongPress();
  };
  const pointerDown = (event: ReactPointerEvent<HTMLButtonElement>) => {
    if (!image.url || event.pointerType === "mouse") return;
    clearLongPress();
    longPress.current = {
      timer: window.setTimeout(() => {
        longPress.current = undefined;
        suppressClick.current = Date.now() + 900;
        openMenu(event.clientX, event.clientY, true);
      }, 480),
      x: event.clientX,
      y: event.clientY,
    };
  };
  const pointerMove = (event: ReactPointerEvent<HTMLButtonElement>) => {
    const press = longPress.current;
    if (!press || Math.hypot(event.clientX - press.x, event.clientY - press.y) <= 10) return;
    clearLongPress();
  };
  const position = menu ? imageMenuPosition(menu.x, menu.y, MENU_WIDTH, SINGLE_MENU_HEIGHT, window.innerWidth, window.innerHeight) : undefined;

  return <>
    <button
      ref={tile}
      type="button"
      className={`message-image message-video is-loaded ${failed ? "is-failed" : ""} ${fitImage && ratio !== undefined ? "is-fitted" : ""}`}
      style={fitImage && ratio !== undefined ? { "--message-image-ratio": ratio } as CSSProperties : undefined}
      aria-label={failed ? `视频无法预览，点击下载：${image.name}` : `播放视频 ${image.name}`}
      title={failed ? `${image.name}（点击下载）` : `播放视频 ${image.name}`}
      onClick={() => {
        if (Date.now() < suppressClick.current) return;
        openViewer();
      }}
      onContextMenu={(event) => {
        event.preventDefault();
        event.stopPropagation();
        openMenu(event.clientX, event.clientY);
      }}
      onKeyDown={(event) => {
        if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
        event.preventDefault();
        const box = event.currentTarget.getBoundingClientRect();
        openMenu(box.right - 8, box.top + 8);
      }}
      onPointerDown={pointerDown}
      onPointerMove={pointerMove}
      onPointerUp={pointerUp}
      onPointerCancel={clearLongPress}
      onPointerLeave={clearLongPress}
      onDragStart={(event) => event.preventDefault()}
    >
      {failed ? (
        <span className="message-image-failed"><Film size={20}/><span>{image.name}</span></span>
      ) : <>
        <video
          src={image.previewUrl}
          muted
          playsInline
          preload="metadata"
          tabIndex={-1}
          onLoadedMetadata={({ currentTarget: video }) => {
            setDuration(formatVideoDuration(video.duration));
            if (fitImage && video.videoWidth && video.videoHeight) {
              setDimensions({ source: image.previewUrl, ratio: video.videoWidth / video.videoHeight });
            }
          }}
          onError={() => setFailed(true)}
        />
        <span className="message-video-play" aria-hidden="true"><Play size={20} fill="currentColor"/></span>
        {duration ? <span className="message-video-duration" aria-hidden="true">{duration}</span> : null}
      </>}
    </button>

    {menu && position ? createPortal(
      <div ref={menuRef} className="image-context-menu" role="menu" aria-label="视频操作" style={{ left: position.left, top: position.top }} onContextMenu={(event) => event.preventDefault()}>
        <button type="button" role="menuitem" onClick={() => { if (Date.now() >= menuGuard.current) void download(); }}><Download size={15}/>下载视频</button>
      </div>, root) : null}

    {viewer ? <ImageLightbox kind="video" src={image.previewUrl} alt={image.alt} deleteLabel="删除视频" onClose={closeViewer} onDownload={image.url ? download : undefined} onDelete={onDelete ? () => onDelete(image) : undefined}/> : null}

    {notice ? createPortal(<div className="image-notice" role="status" aria-live="polite">{notice}</div>, root) : null}
  </>;
}

export function MessageImages({
  images,
  fitImage = true,
  messageKey,
  onDelete,
}: {
  images: readonly MessageImage[];
  fitImage?: boolean;
  messageKey?: string;
  onDelete?: (image: MessageImage) => Promise<void>;
}) {
  const gallery = useContext(ImageGalleryContext);
  const [localViewer, setLocalViewer] = useState<{ index: number; source: string; id: string } | null>(null);
  const videos = useMemo(() => images.filter((item) => item.kind === "video"), [images]);
  const photoImages = useMemo(() => images.filter((item) => item.kind !== "video"), [images]);

  const localItems = useMemo(() => {
    if (!localViewer) return [];
    return photoImages.map((item) => toLightboxImageItem(item, {
      key: `${messageKey ?? ""}:${item.id}`,
      src: item.id === localViewer.id ? localViewer.source : undefined,
      onDelete: onDelete ? () => onDelete(item) : undefined,
    }));
  }, [localViewer, photoImages, messageKey, onDelete]);

  if (!images.length) return null;
  return <>
    {videos.length > 0 ? (
      <div className="message-media">
        {videos.map((image) => (
          <MessageVideoTile key={image.id} image={image} fitImage={fitImage} onDelete={onDelete}/>
        ))}
      </div>
    ) : null}
    {photoImages.length > 0 ? (
      <div
        className="message-media message-media-queue"
        role="group"
        aria-label="消息图片"
        onWheel={(event) => {
          const strip = event.currentTarget;
          if (strip.scrollWidth <= strip.clientWidth) return;
          if (Math.abs(event.deltaY) > Math.abs(event.deltaX)) {
            event.preventDefault();
            strip.scrollLeft += event.deltaY;
          }
        }}
      >
        {photoImages.map((image) => (
          <MessageImageTile
            key={image.id}
            image={image}
            fitImage={false}
            onOpen={(source) => {
              if (gallery) {
                gallery.openImage({ messageKey, image, source });
              } else {
                const idx = photoImages.findIndex((item) => item.id === image.id);
                setLocalViewer({ index: Math.max(0, idx), source, id: image.id });
              }
            }}
          />
        ))}
      </div>
    ) : null}
    {localViewer && localItems.length > 0 ? (
      <ImageLightbox
        items={localItems}
        initialIndex={localViewer.index}
        onClose={() => setLocalViewer(null)}
      />
    ) : null}
  </>;
}
