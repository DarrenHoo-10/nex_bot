import { useCallback, useEffect, useRef, useState } from "react";
import { Camera, Check, Images } from "lucide-react";
import { desktop, type NativeEncodedPhoto, type NativePhotoItem } from "../api";
import { userErrorText } from "../../lib/http-errors";
import { addBackStep } from "../android-back";
import { isExposed } from "../ui/overlay";

export function isAndroidPhotoTraySupported(): boolean {
  return desktop?.platform === "android" && typeof desktop.recentPhotos === "function";
}

function encodedPhotosToFiles(items: NativeEncodedPhoto[]): File[] {
  return items.map((item, index) => {
    const raw = atob(item.base64);
    const bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    const mime = item.mime || "image/jpeg";
    return new File([bytes], item.name || `photo-${index + 1}.jpg`, { type: mime });
  });
}

export interface PhotoTrayProps {
  maxCount: number;
  disabled?: boolean;
  onSendFiles: (files: File[]) => void | Promise<void>;
  onError: (message: string) => void;
  onClose: () => void;
}

/** Feishu-style inline photo tray for Android WebView (camera + gallery rail, recent photos strip, 原图 + 发送 bar). */
export function PhotoTray({ maxCount, disabled = false, onSendFiles, onError, onClose }: PhotoTrayProps) {
  const [loading, setLoading] = useState(true);
  const [permission, setPermission] = useState<"granted" | "limited" | "denied">("granted");
  const [items, setItems] = useState<NativePhotoItem[]>([]);
  const [selected, setSelected] = useState<string[]>([]);
  const [original, setOriginal] = useState(false);
  const [busy, setBusy] = useState(false);
  const mounted = useRef(true);
  const tray = useRef<HTMLElement>(null);

  const loadRecent = useCallback(async (requestPermission: boolean) => {
    if (!desktop?.recentPhotos) return;
    try {
      const result = await desktop.recentPhotos(requestPermission);
      if (!mounted.current) return;
      setPermission(result.permission);
      setItems(result.items ?? []);
      setSelected((prev) => {
        const valid = new Set((result.items ?? []).map((item) => item.id));
        const next = prev.filter((id) => valid.has(id));
        return next.length === prev.length ? prev : next;
      });
    } catch (error) {
      if (mounted.current) onError(userErrorText(error, "读取相册失败"));
    } finally {
      if (mounted.current) setLoading(false);
    }
  }, [onError]);

  useEffect(() => {
    mounted.current = true;
    void loadRecent(true);
    const handleFocus = () => { void loadRecent(false); };
    window.addEventListener("focus", handleFocus);
    return () => {
      mounted.current = false;
      window.removeEventListener("focus", handleFocus);
    };
  }, [loadRecent]);
  // Covered or on a hidden tab, the tray leaves the gesture to whatever is on top.
  useEffect(() => addBackStep(() => {
    if (!tray.current || !isExposed(tray.current)) return false;
    onClose();
    return true;
  }), [onClose]);

  const toggleItem = (id: string) => {
    if (busy || disabled) return;
    setSelected((prev) => {
      if (prev.includes(id)) return prev.filter((item) => item !== id);
      if (maxCount <= 0) {
        onError("最多添加 5 张图片");
        return prev;
      }
      if (prev.length >= maxCount) {
        onError(`最多还可选择 ${maxCount} 张图片`);
        return prev;
      }
      return [...prev, id];
    });
  };

  const handleCamera = async () => {
    if (busy || disabled || !desktop?.takePhoto) return;
    if (maxCount <= 0) {
      onError("最多添加 5 张图片");
      return;
    }
    setBusy(true);
    try {
      const encoded = await desktop.takePhoto(original);
      if (!mounted.current) return;
      if (encoded.length > 0) {
        const files = encodedPhotosToFiles(encoded);
        onClose();
        await onSendFiles(files);
      }
    } catch (error) {
      if (mounted.current) onError(userErrorText(error, "拍照失败"));
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const handleGallery = async () => {
    if (busy || disabled || !desktop?.pickGalleryPhotos) return;
    if (maxCount <= 0) {
      onError("最多添加 5 张图片");
      return;
    }
    setBusy(true);
    try {
      const encoded = await desktop.pickGalleryPhotos(maxCount, original);
      if (!mounted.current) return;
      if (encoded.length > 0) {
        const files = encodedPhotosToFiles(encoded);
        onClose();
        await onSendFiles(files);
      }
    } catch (error) {
      if (mounted.current) onError(userErrorText(error, "选择图片失败"));
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const handleSend = async () => {
    if (busy || disabled || selected.length === 0 || !desktop?.readPhotos) return;
    setBusy(true);
    try {
      const encoded = await desktop.readPhotos(selected, original);
      if (!mounted.current) return;
      if (encoded.length > 0) {
        const files = encodedPhotosToFiles(encoded);
        onClose();
        await onSendFiles(files);
      }
    } catch (error) {
      if (mounted.current) onError(userErrorText(error, "读取图片失败"));
    } finally {
      if (mounted.current) setBusy(false);
    }
  };

  const handleOpenSettings = () => {
    void desktop?.openPhotoSettings?.().catch((error) => {
      if (mounted.current) onError(userErrorText(error, "无法打开权限设置"));
    });
  };

  const sendDisabled = disabled || busy || selected.length === 0;

  return (
    <section ref={tray} className="photo-tray" aria-label="图片选择">
      <div className="photo-tray-stage">
        <div className="photo-tray-rail">
          <button
            type="button"
            className="photo-tray-rail-btn"
            aria-label="拍照"
            title="拍照"
            disabled={disabled || busy}
            onClick={() => void handleCamera()}
          >
            <Camera size={22} strokeWidth={1.9} aria-hidden="true" />
          </button>
          <button
            type="button"
            className="photo-tray-rail-btn"
            aria-label="系统相册"
            title="系统相册"
            disabled={disabled || busy}
            onClick={() => void handleGallery()}
          >
            <Images size={22} strokeWidth={1.9} aria-hidden="true" />
          </button>
        </div>

        <div className="photo-tray-strip" role="listbox" aria-label="最近照片" aria-multiselectable="true">
          {loading ? (
            <div className="photo-tray-skeletons" aria-hidden="true">
              <span className="photo-tray-skeleton" />
              <span className="photo-tray-skeleton" />
              <span className="photo-tray-skeleton" />
            </div>
          ) : permission === "denied" ? (
            <div className="photo-tray-empty">
              <span>未开启相册权限</span>
              <button type="button" className="photo-tray-settings-btn" onClick={handleOpenSettings}>去设置</button>
            </div>
          ) : items.length === 0 ? (
            <div className="photo-tray-empty">
              <span>{permission === "limited" ? "暂无已授权照片" : "暂无照片"}</span>
              {permission === "limited" ? (
                <button type="button" className="photo-tray-settings-btn" onClick={() => void handleGallery()}>系统相册</button>
              ) : null}
            </div>
          ) : (
            items.map((item) => {
              const index = selected.indexOf(item.id);
              const isSelected = index >= 0;
              return (
                <button
                  key={item.id}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  aria-label={isSelected ? `已选第 ${index + 1} 张：${item.name}` : `选择图片 ${item.name}`}
                  className={isSelected ? "photo-tray-tile is-selected" : "photo-tray-tile"}
                  disabled={disabled || busy}
                  onClick={() => toggleItem(item.id)}
                >
                  <img src={item.thumbUrl} alt="" loading="lazy" decoding="async" draggable={false} />
                  <span className={isSelected ? "photo-tray-badge is-selected" : "photo-tray-badge"} aria-hidden="true">
                    {isSelected ? index + 1 : null}
                  </span>
                </button>
              );
            })
          )}
        </div>
      </div>

      <div className="photo-tray-bar">
        <button
          type="button"
          className="photo-tray-original"
          role="checkbox"
          aria-checked={original}
          disabled={disabled || busy}
          onClick={() => setOriginal((prev) => !prev)}
        >
          <span className={original ? "photo-tray-check is-checked" : "photo-tray-check"} aria-hidden="true">
            {original ? <Check size={12} strokeWidth={3} /> : null}
          </span>
          <span>原图</span>
        </button>

        <button
          type="button"
          className="photo-tray-send"
          disabled={sendDisabled}
          onClick={() => void handleSend()}
        >
          {busy ? "发送中…" : selected.length > 0 ? `发送 (${selected.length})` : "发送"}
        </button>
      </div>
    </section>
  );
}
