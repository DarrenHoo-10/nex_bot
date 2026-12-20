import { desktop } from "./api";

export interface ImageCopyTarget {
  /** Currently rendered image src (blob:, data:, or URL). */
  src?: string;
  /** Original server URL with real image MIME (e.g. /api/attachments/:id or /api/cli-agents/images/:id). */
  copyUrl?: string;
  /** Download URL fallback. */
  url?: string;
  /** Outgoing local file when not yet uploaded. */
  localFile?: File;
  name?: string;
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}

async function blobToPng(blob: Blob): Promise<Blob> {
  if (blob.type === "image/png") return blob;
  const objectUrl = URL.createObjectURL(blob);
  try {
    return await imageUrlToPng(objectUrl);
  } finally {
    URL.revokeObjectURL(objectUrl);
  }
}

function imageUrlToPng(src: string): Promise<Blob> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.crossOrigin = "anonymous";
    img.onload = () => {
      const width = img.naturalWidth || img.width;
      const height = img.naturalHeight || img.height;
      if (!width || !height) {
        reject(new Error("无法读取图片尺寸"));
        return;
      }
      const canvas = document.createElement("canvas");
      canvas.width = width;
      canvas.height = height;
      const ctx = canvas.getContext("2d");
      if (!ctx) {
        reject(new Error("无法初始化画布"));
        return;
      }
      ctx.drawImage(img, 0, 0, width, height);
      canvas.toBlob((out) => {
        if (out) resolve(out);
        else reject(new Error("无法转换图片格式"));
      }, "image/png");
    };
    img.onerror = () => reject(new Error("图片加载失败"));
    img.src = src;
  });
}

async function fetchBlob(url: string): Promise<Blob> {
  const response = await fetch(url, { credentials: "same-origin" });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return await response.blob();
}

async function resolveRawBlob(target: ImageCopyTarget): Promise<Blob> {
  if (target.localFile) return target.localFile;
  const candidates = [target.copyUrl, target.src, target.url].filter(
    (value, index, list): value is string => !!value && list.indexOf(value) === index,
  );
  let lastError: unknown;
  for (const candidate of candidates) {
    try {
      const blob = await fetchBlob(candidate);
      if (blob.size > 0) return blob;
    } catch (error) {
      lastError = error;
    }
  }
  if (target.src) return await imageUrlToPng(target.src);
  throw lastError instanceof Error ? lastError : new Error("无法获取图片内容");
}

async function resolvePngBlob(target: ImageCopyTarget): Promise<Blob> {
  const raw = await resolveRawBlob(target);
  return await blobToPng(raw);
}

function isServerMediaPath(url: string | undefined): url is string {
  return !!url && (
    url.startsWith("/api/attachments/")
    || url.startsWith("/api/cli-agents/images/")
    || url.startsWith("/api/cli-agents/file/raw")
  );
}

export async function copyImageToClipboard(target: ImageCopyTarget): Promise<void> {
  if (desktop?.platform === "android" && desktop.copyImage) {
    const serverPath = isServerMediaPath(target.copyUrl)
      ? target.copyUrl
      : isServerMediaPath(target.url)
        ? target.url
        : undefined;
    if (serverPath) {
      await desktop.copyImage({ url: serverPath, name: target.name });
      return;
    }
    const blob = await resolveRawBlob(target);
    const bytes = new Uint8Array(await blob.arrayBuffer());
    await desktop.copyImage({
      base64: bytesToBase64(bytes),
      mime: blob.type || "image/png",
      name: target.name,
    });
    return;
  }

  if (desktop?.copyImage) {
    const png = await resolvePngBlob(target);
    const bytes = new Uint8Array(await png.arrayBuffer());
    await desktop.copyImage({ base64: bytesToBase64(bytes), mime: "image/png", name: target.name });
    return;
  }

  if (typeof navigator === "undefined" || !navigator.clipboard?.write || typeof ClipboardItem === "undefined") {
    throw new Error("当前环境不支持复制图片，请使用下载图片");
  }

  // Pass a Promise<Blob> into ClipboardItem first so Safari and strict Chromium
  // keep the transient user gesture alive across async fetches.
  try {
    const item = new ClipboardItem({ "image/png": resolvePngBlob(target) });
    await navigator.clipboard.write([item]);
    return;
  } catch {
    // Retry once with an already-resolved Blob in case the browser rejected a Promise value.
    const png = await resolvePngBlob(target);
    await navigator.clipboard.write([new ClipboardItem({ "image/png": png })]);
  }
}

export async function downloadMediaUrl(url: string, name: string): Promise<void> {
  if (desktop?.downloadAttachment) {
    await desktop.downloadAttachment(url, name);
    return;
  }
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.rel = "noopener";
  document.body.append(link);
  link.click();
  link.remove();
}
