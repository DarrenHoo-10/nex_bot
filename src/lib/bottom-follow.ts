import { useCallback, useEffect, useLayoutEffect, useRef, type MutableRefObject, type RefObject } from "react";

/** Subpixel slack for "at the rest position" — not a magnet zone. A larger
 * value used to re-pin follow ~48px early and then jump the pane to the end. */
export const BOTTOM_FOLLOW_THRESHOLD = 4;

/**
 * Resume automatic bottom-follow only when the reader is already at the
 * rest position and still moving toward it. Re-pinning must not imply a
 * snap; the scroll effect follows new content, it does not yank the viewport.
 */
export function shouldResumeBottomFollow({
  following,
  previousScrollTop,
  scrollTop,
  distanceFromBottom,
}: {
  following: boolean;
  previousScrollTop: number;
  scrollTop: number;
  distanceFromBottom: number;
}): boolean {
  return !following && scrollTop > previousScrollTop && distanceFromBottom < BOTTOM_FOLLOW_THRESHOLD;
}

interface BottomFollowScroller {
  scrollHeight: number;
  scrollTo(options?: ScrollToOptions): void;
}

/** Follow content growth only while the reader remains pinned to the tail. */
export function followBottomGrowth(scroller: BottomFollowScroller, following: boolean): boolean {
  if (!following) return false;
  scroller.scrollTo({ top: scroller.scrollHeight });
  return true;
}

/**
 * Keep a pinned transcript at its true bottom when descendants mount or
 * resize after the parent's one-shot message scroll (for example TurnPresence).
 */
export function useBottomFollowResize(
  scrollRef: RefObject<HTMLElement | null>,
  transcriptRef: RefObject<HTMLElement | null>,
  followingRef: RefObject<boolean>,
  observeKey: string | null,
): void {
  useLayoutEffect(() => {
    const scroller = scrollRef.current;
    const transcript = transcriptRef.current;
    if (!scroller || !transcript || observeKey === null) return;

    const observer = new ResizeObserver(() => {
      followBottomGrowth(scroller, followingRef.current);
    });
    observer.observe(transcript);
    // Composer rows and attachment chips change the viewport height without
    // resizing the transcript. Keep the same bottom anchor in that case too.
    observer.observe(scroller);
    return () => observer.disconnect();
  }, [followingRef, observeKey, scrollRef, transcriptRef]);
}

export interface TranscriptScrollOptions {
  scrollRef: RefObject<HTMLElement | null>;
  contentRef: RefObject<HTMLElement | null>;
  /** Changes when switching to a different conversation/session. */
  observeKey: string | null;
  /** Optional hysteresis thresholds (px) for showing a "jump to bottom" pill. */
  pillShowDistance?: number;
  pillHideDistance?: number;
  onFollowingChange?: (following: boolean) => void;
  onPillChange?: (showPill: boolean) => void;
}

export interface TranscriptScrollController {
  followingRef: MutableRefObject<boolean>;
  /** Call from the scroll container's React `onScroll`. */
  onScroll: () => void;
  /** Force-pin to bottom (e.g. on user send or clicking the jump-to-bottom pill). */
  pinToBottom: (behavior?: ScrollBehavior) => void;
  /** Explicitly detach bottom-follow (e.g. expanding a disclosure or jumping to a quote/turn). */
  detach: () => void;
  /** Snapshot current scroll height/top before prepending older history. */
  capturePrependAnchor: () => void;
  /** Restore a pending prepend anchor, or keep the viewport pinned if following. Call inside useLayoutEffect. */
  applyLayout: () => void;
  /** Reset scroll state (e.g. when switching sessions without remounting). */
  reset: (pinned?: boolean) => void;
}

/**
 * Unified transcript scroll controller:
 * - Distinguishes real user upward scroll intent (wheel, touch drag, scrollbar drag,
 *   keyboard navigation) from streaming growth, DPI subpixel rounding, and layout-shrink clamping.
 * - Keeps the viewport anchored during prepend pagination (`capturePrependAnchor`).
 * - Prevents scroll fighting between ResizeObserver, layout effects, and user gestures.
 */
export function useTranscriptScroll({
  scrollRef,
  contentRef,
  observeKey,
  pillShowDistance = 240,
  pillHideDistance = 120,
  onFollowingChange,
  onPillChange,
}: TranscriptScrollOptions): TranscriptScrollController {
  const followingRef = useRef(true);
  const anchorRef = useRef<{ height: number; top: number } | null>(null);
  const lastScrollTopRef = useRef(0);
  const programmaticUntilRef = useRef(0);
  const userIntentUpUntilRef = useRef(0);
  const touchStartYRef = useRef<number | null>(null);
  const pillVisibleRef = useRef(false);

  const onFollowingChangeRef = useRef(onFollowingChange);
  onFollowingChangeRef.current = onFollowingChange;
  const onPillChangeRef = useRef(onPillChange);
  onPillChangeRef.current = onPillChange;

  const setFollowing = useCallback((next: boolean) => {
    if (followingRef.current === next) return;
    followingRef.current = next;
    onFollowingChangeRef.current?.(next);
  }, []);

  const updatePill = useCallback((distance: number, following: boolean) => {
    if (!onPillChangeRef.current) return;
    const next = following
      ? false
      : pillVisibleRef.current
        ? distance > pillHideDistance
        : distance > pillShowDistance;
    if (pillVisibleRef.current !== next) {
      pillVisibleRef.current = next;
      onPillChangeRef.current(next);
    }
  }, [pillHideDistance, pillShowDistance]);

  const scrollToTail = useCallback((behavior: ScrollBehavior = "auto") => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const targetTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
    programmaticUntilRef.current = performance.now() + (behavior === "smooth" ? 450 : 90);
    if (behavior === "smooth") {
      scroller.scrollTo({ top: scroller.scrollHeight, behavior: "smooth" });
    } else if (Math.abs(scroller.scrollTop - targetTop) > 0.5) {
      scroller.scrollTop = scroller.scrollHeight;
    }
    lastScrollTopRef.current = scroller.scrollTop;
    updatePill(0, true);
  }, [scrollRef, updatePill]);

  const pinToBottom = useCallback((behavior: ScrollBehavior = "auto") => {
    userIntentUpUntilRef.current = 0;
    anchorRef.current = null;
    setFollowing(true);
    scrollToTail(behavior);
  }, [scrollToTail, setFollowing]);

  const detach = useCallback(() => {
    setFollowing(false);
  }, [setFollowing]);

  const capturePrependAnchor = useCallback(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    anchorRef.current = { height: scroller.scrollHeight, top: scroller.scrollTop };
  }, [scrollRef]);

  const reset = useCallback((pinned = true) => {
    anchorRef.current = null;
    userIntentUpUntilRef.current = 0;
    programmaticUntilRef.current = 0;
    lastScrollTopRef.current = 0;
    setFollowing(pinned);
    if (pillVisibleRef.current) {
      pillVisibleRef.current = false;
      onPillChangeRef.current?.(false);
    }
  }, [setFollowing]);

  const applyLayout = useCallback(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const anchor = anchorRef.current;
    if (anchor) {
      anchorRef.current = null;
      programmaticUntilRef.current = performance.now() + 90;
      const nextTop = anchor.top + (scroller.scrollHeight - anchor.height);
      scroller.scrollTop = nextTop;
      lastScrollTopRef.current = scroller.scrollTop;
      return;
    }
    if (followingRef.current) {
      scrollToTail("auto");
    }
  }, [scrollRef, scrollToTail]);

  const onScroll = useCallback(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const now = performance.now();
    const scrollTop = scroller.scrollTop;
    const distance = Math.max(0, scroller.scrollHeight - scrollTop - scroller.clientHeight);
    const prevTop = lastScrollTopRef.current;
    lastScrollTopRef.current = scrollTop;

    // Ignore scroll events directly emitted by our own scrollTop / scrollTo updates
    // unless the user actively gestured upward after the programmatic call.
    const userUp = now <= userIntentUpUntilRef.current;
    if (now <= programmaticUntilRef.current && !userUp) {
      updatePill(distance, followingRef.current);
      return;
    }

    const movedUp = scrollTop < prevTop - 1;
    const movedDown = scrollTop > prevTop + 0.5;
    const atBottom = distance <= BOTTOM_FOLLOW_THRESHOLD;

    if (followingRef.current) {
      // Never detach when still at bottom (e.g. layout-shrink scrollTop clamping).
      // Only detach on genuine upward user intent or a clear upward scroll away from the tail.
      if (!atBottom && (userUp || (movedUp && distance > 20))) {
        setFollowing(false);
      }
    } else if (atBottom && (movedDown || distance <= 1)) {
      setFollowing(true);
    }

    updatePill(distance, followingRef.current);
  }, [scrollRef, setFollowing, updatePill]);

  // Passive user-intent listeners so upward scroll always detaches immediately,
  // while streaming content growth never falsely detaches follow mode.
  useEffect(() => {
    const scroller = scrollRef.current;
    if (!scroller || observeKey === null) return;

    const markUp = () => {
      userIntentUpUntilRef.current = performance.now() + 260;
      programmaticUntilRef.current = 0;
    };
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY < 0) markUp();
    };
    const onTouchStart = (event: TouchEvent) => {
      touchStartYRef.current = event.touches[0]?.clientY ?? null;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY;
      if (y === undefined) return;
      if (touchStartYRef.current !== null && y - touchStartYRef.current > 3) {
        markUp();
      }
      touchStartYRef.current = y;
    };
    const onTouchEnd = () => {
      touchStartYRef.current = null;
    };
    const onPointerDown = (event: PointerEvent) => {
      // Clicking or dragging the vertical scrollbar thumb on the right edge.
      const rect = scroller.getBoundingClientRect();
      if (event.clientX >= rect.right - 22 && scroller.scrollHeight > scroller.clientHeight + 2) {
        markUp();
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "PageUp" || event.key === "ArrowUp" || event.key === "Home") {
        markUp();
      }
    };

    scroller.addEventListener("wheel", onWheel, { passive: true });
    scroller.addEventListener("touchstart", onTouchStart, { passive: true });
    scroller.addEventListener("touchmove", onTouchMove, { passive: true });
    scroller.addEventListener("touchend", onTouchEnd, { passive: true });
    scroller.addEventListener("pointerdown", onPointerDown, { passive: true });
    scroller.addEventListener("keydown", onKeyDown, { passive: true });
    return () => {
      scroller.removeEventListener("wheel", onWheel);
      scroller.removeEventListener("touchstart", onTouchStart);
      scroller.removeEventListener("touchmove", onTouchMove);
      scroller.removeEventListener("touchend", onTouchEnd);
      scroller.removeEventListener("pointerdown", onPointerDown);
      scroller.removeEventListener("keydown", onKeyDown);
    };
  }, [observeKey, scrollRef]);

  // Keep pinned transcript at tail when descendants or viewport resize (images, composer height, streaming).
  useLayoutEffect(() => {
    const scroller = scrollRef.current;
    const content = contentRef.current;
    if (!scroller || !content || observeKey === null || typeof ResizeObserver === "undefined") return;

    const observer = new ResizeObserver(() => {
      if (anchorRef.current) return;
      if (followingRef.current) {
        scrollToTail("auto");
      } else {
        const distance = Math.max(0, scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight);
        updatePill(distance, false);
      }
    });
    observer.observe(content);
    observer.observe(scroller);
    return () => observer.disconnect();
  }, [contentRef, observeKey, scrollRef, scrollToTail, updatePill]);

  return {
    followingRef,
    onScroll,
    pinToBottom,
    detach,
    capturePrependAnchor,
    applyLayout,
    reset,
  };
}
