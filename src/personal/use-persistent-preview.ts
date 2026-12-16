import { useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { cliImageId } from "../../shared/cli-images";
import { localCacheScope, queueLocalCache, readLocalCache, sentPreview } from "./local-content-cache";

const localURLs = new WeakMap<Blob, { url: string; users: number }>();

export function useLocalImageURL(bytes?: Blob) {
  const [source, setSource] = useState<{ bytes: Blob; url: string }>();
  useLayoutEffect(() => {
    if (!bytes) { setSource(undefined); return; }
    try {
      const entry = localURLs.get(bytes) ?? { url: URL.createObjectURL(bytes), users: 0 };
      localURLs.set(bytes, entry);
      entry.users++;
      setSource({ bytes, url: entry.url });
      return () => {
        entry.users--;
        // The composer unmounts its thumbnail in the same commit that mounts the outgoing bubble.
        queueMicrotask(() => {
          if (entry.users || localURLs.get(bytes) !== entry) return;
          localURLs.delete(bytes);
          URL.revokeObjectURL(entry.url);
        });
      };
    } catch {
      const reader = new FileReader();
      reader.onload = () => { if (typeof reader.result === "string") setSource({ bytes, url: reader.result }); };
      reader.readAsDataURL(bytes);
      return () => { reader.onload = null; reader.abort(); };
    }
  }, [bytes]);
  return source?.bytes === bytes ? source?.url : undefined;
}

export function usePersistentPreview(path: string, target: RefObject<HTMLElement | null>, file?: File) {
  return usePreviewSource(path, target, file).source;
}

// Sent images keep their local preview even after the server provides a download URL.
// A remote thumbnail can also use a blob URL, so track where the bytes came from.
export function usePreviewSource(path: string, target: RefObject<HTMLElement | null>, file?: File) {
  const cli = !!cliImageId(path);
  const url = cli ? path + "?preview=1" : path;
  const [preview, setPreview] = useState<{ url: string; source: string; scope: string | undefined }>();
  const scope = localCacheScope();
  const local = useMemo(() => file ?? sentPreview(scope, url), [file, scope, url]);
  const localURL = useLocalImageURL(local);
  const eligible = !local && !!scope && (cli || /^\/api\/attachments\/[a-zA-Z0-9_-]+\?preview=1(?:&compact=1)?$/.test(url));
  // If this image already rendered using the direct URL before `scope` initialized, keep showing
  // `url` while IndexedDB/blob hydration runs so the <img> never unmounts and reflashes.
  const directRenderedUrlRef = useRef<string | null>(null);
  if (!eligible && url) directRenderedUrlRef.current = url;
  useEffect(() => {
    if (!eligible) return;
    const abort = new AbortController();
    let objectUrl: string | undefined;
    const load = async () => {
      let bytes = await readLocalCache<Blob>(scope, "image:" + url, true);
      if (abort.signal.aborted || scope !== localCacheScope()) return;
      if (!bytes) {
        const response = await fetch(url, { signal: abort.signal, credentials: "same-origin", redirect: "error" });
        if (!response.ok) throw new Error(String(response.status));
        bytes = await response.blob();
        if (!/^image\/(?:png|jpeg|webp)$/.test(bytes.type)) throw new Error("图片加载失败");
        if (abort.signal.aborted || scope !== localCacheScope()) return;
        if (bytes.size <= 2 * 1024 * 1024) queueLocalCache(scope, "image:" + url, bytes);
      }
      objectUrl = URL.createObjectURL(bytes);
      setPreview({ url, scope, source: objectUrl });
    };
    const start = () => void load().catch(() => { if (!abort.signal.aborted) setPreview({ url, scope, source: url }); });
    const observer = typeof IntersectionObserver === "function" && target.current
      ? new IntersectionObserver((entries) => { if (entries.some(entry => entry.isIntersecting)) { observer?.disconnect(); start(); } })
      : undefined;
    if (observer && target.current) observer.observe(target.current);
    else start();
    return () => { abort.abort(); observer?.disconnect(); if (objectUrl) URL.revokeObjectURL(objectUrl); };
  }, [eligible, scope, target, url]);
  if (local) return { source: localURL, local: true };
  if (!eligible) return { source: url, local: url.startsWith("blob:") || url.startsWith("data:") };
  const source = preview?.url === url && preview.scope === scope
    ? preview.source : directRenderedUrlRef.current === url ? url : undefined;
  return { source, local: false };
}
