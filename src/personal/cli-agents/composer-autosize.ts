import { useEffect, useLayoutEffect, useRef, type RefObject } from "react";

export const COMPOSER_MAX_HEIGHT = 140;

interface PendingState {
  rafId: number | null;
  timerId: ReturnType<typeof setTimeout> | null;
  needsMeasure: boolean;
}

export function supportsFieldSizing(): boolean {
  try {
    return typeof CSS !== "undefined" && typeof CSS.supports === "function" && CSS.supports("field-sizing", "content");
  } catch {
    return false;
  }
}

function readHeightBounds(el: HTMLTextAreaElement): { minHeight: number; maxHeight: number } {
  if (typeof getComputedStyle !== "function") return { minHeight: 0, maxHeight: COMPOSER_MAX_HEIGHT };
  const style = getComputedStyle(el);
  const parsedMax = Number.parseFloat(style.maxHeight);
  const parsedMin = Number.parseFloat(style.minHeight);
  const maxHeight =
    Number.isFinite(parsedMax) && parsedMax > 0 ? Math.min(COMPOSER_MAX_HEIGHT, parsedMax) : COMPOSER_MAX_HEIGHT;
  const minHeight = Number.isFinite(parsedMin) && parsedMin > 0 ? Math.min(parsedMin, maxHeight) : 0;
  return { minHeight, maxHeight };
}

function measureTextarea(el: HTMLTextAreaElement): boolean {
  if (!el.isConnected) return false;
  if (!el.value.length) {
    if (el.style.height) el.style.height = "";
    return true;
  }
  const prevScrollTop = el.scrollTop;
  const atEnd =
    typeof document !== "undefined" &&
    document.activeElement === el &&
    el.selectionStart === el.value.length &&
    el.selectionEnd === el.value.length;
  el.style.height = "auto";
  const measured = el.scrollHeight;
  if (measured <= 0) {
    el.style.height = "";
    return false;
  }
  const { minHeight, maxHeight } = readHeightBounds(el);
  const nextHeight = Math.min(measured, maxHeight);
  el.style.height = nextHeight <= minHeight ? "" : `${nextHeight}px`;
  if (atEnd && measured > nextHeight) el.scrollTop = measured;
  else if (prevScrollTop > 0) el.scrollTop = prevScrollTop;
  return true;
}

function cancelScheduled(pending: PendingState): void {
  if (pending.rafId !== null) {
    if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(pending.rafId);
    pending.rafId = null;
  }
  if (pending.timerId !== null) {
    clearTimeout(pending.timerId);
    pending.timerId = null;
  }
}

function scheduleMeasure(pending: PendingState, ref: RefObject<HTMLTextAreaElement | null>, nativeRef: RefObject<boolean>): void {
  if (pending.rafId !== null || pending.timerId !== null) return;
  const run = () => {
    pending.rafId = null;
    pending.timerId = null;
    const el = ref.current;
    if (el && !nativeRef.current) pending.needsMeasure = !measureTextarea(el);
  };
  if (typeof requestAnimationFrame === "function") pending.rafId = requestAnimationFrame(run);
  else pending.timerId = setTimeout(run, 0);
}

/**
 * Autosizes the composer textarea: uses CSS `field-sizing: content` when supported; otherwise
 * coalesces fallback measurements to at most once per frame (no text scanning or width/newline
 * guessing), re-measures on width changes or hidden-to-visible recovery, and preserves scroll.
 */
export function useComposerAutosize(
  ref: RefObject<HTMLTextAreaElement | null>,
  text: string,
  resetKey: string,
  widthSource: "field" | "parent" = "field",
): void {
  const nativeRef = useRef(false);
  const didMountRef = useRef(false);
  const lastResetKeyRef = useRef(resetKey);
  const pendingRef = useRef<PendingState>({ rafId: null, timerId: null, needsMeasure: false });

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const pending = pendingRef.current;
    nativeRef.current = supportsFieldSizing();
    if (nativeRef.current) {
      if (el.style.height) el.style.height = "";
      return;
    }
    if (widthSource === "parent") scheduleMeasure(pending, ref, nativeRef);
    else pending.needsMeasure = !measureTextarea(el);
    let lastWidth = -1;
    const handleWidth = (width: number) => {
      if (width <= 0) {
        lastWidth = 0;
        pending.needsMeasure = true;
        return;
      }
      if (lastWidth < 0) {
        lastWidth = width;
        if (pending.needsMeasure) scheduleMeasure(pending, ref, nativeRef);
        return;
      }
      if (!pending.needsMeasure && Math.abs(width - lastWidth) < 0.5) return;
      lastWidth = width;
      scheduleMeasure(pending, ref, nativeRef);
    };
    const observer =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver((entries) => {
            const width = entries[entries.length - 1]?.contentRect.width;
            if (typeof width === "number") handleWidth(width);
          })
        : null;
    observer?.observe(widthSource === "parent" ? el.parentElement ?? el : el);
    const onResize = () => {
      if (widthSource === "parent") scheduleMeasure(pending, ref, nativeRef);
      else if (ref.current) handleWidth(ref.current.clientWidth);
    };
    const onVisibility = () => {
      if (typeof document !== "undefined" && document.visibilityState === "visible" && pending.needsMeasure) {
        scheduleMeasure(pending, ref, nativeRef);
      }
    };
    const listenForResize = (!observer || widthSource === "parent") && typeof window !== "undefined";
    if (listenForResize) window.addEventListener("resize", onResize);
    if (typeof document !== "undefined") document.addEventListener("visibilitychange", onVisibility);
    return () => {
      didMountRef.current = false;
      cancelScheduled(pending);
      observer?.disconnect();
      if (listenForResize) window.removeEventListener("resize", onResize);
      if (typeof document !== "undefined") document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [ref, widthSource]);

  useEffect(() => {
    const el = ref.current;
    if (!didMountRef.current) {
      didMountRef.current = true;
      lastResetKeyRef.current = resetKey;
      return;
    }
    if (!el || nativeRef.current) return;
    const pending = pendingRef.current;
    if (lastResetKeyRef.current !== resetKey) {
      lastResetKeyRef.current = resetKey;
      if (widthSource === "parent") {
        scheduleMeasure(pending, ref, nativeRef);
        return;
      }
      cancelScheduled(pending);
      pending.needsMeasure = !measureTextarea(el);
      return;
    }
    if (!text.length) {
      cancelScheduled(pending);
      if (el.style.height) el.style.height = "";
      pending.needsMeasure = false;
      return;
    }
    scheduleMeasure(pending, ref, nativeRef);
  }, [ref, text, resetKey, widthSource]);
}
