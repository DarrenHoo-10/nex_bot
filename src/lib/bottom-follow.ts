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
  /** Called when the scroller or content box changes dimensions (e.g. keyboard/window resize). */
  onResize?: (info: { viewportChanged: boolean; following: boolean }) => void;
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
  pillShowDistance = 480,
  pillHideDistance = 200,
  onFollowingChange,
  onPillChange,
  onResize,
}: TranscriptScrollOptions): TranscriptScrollController {
  const followingRef = useRef(true);
  const anchorRef = useRef<{ height: number; top: number } | null>(null);
  const lastScrollTopRef = useRef(0);
  const lastClientHeightRef = useRef<number | null>(null);
  const lastScrollHeightRef = useRef<number | null>(null);
  const programmaticUntilRef = useRef(0);
  const userIntentUpUntilRef = useRef(0);
  const suppressDetachUntilRef = useRef(0);
  const suppressAutoPinUntilRef = useRef(0);
  const touchStartYRef = useRef<number | null>(null);
  const pillVisibleRef = useRef(false);
  const deferredFollowTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const sessionGenRef = useRef(0);
  const observeKeyRef = useRef(observeKey);
  observeKeyRef.current = observeKey;

  const onFollowingChangeRef = useRef(onFollowingChange);
  onFollowingChangeRef.current = onFollowingChange;
  const onPillChangeRef = useRef(onPillChange);
  onPillChangeRef.current = onPillChange;
  const onResizeRef = useRef(onResize);
  onResizeRef.current = onResize;

  const clearDeferredFollow = useCallback(() => {
    if (deferredFollowTimerRef.current !== null) {
      clearTimeout(deferredFollowTimerRef.current);
      deferredFollowTimerRef.current = null;
    }
  }, []);

  const setFollowing = useCallback((next: boolean) => {
    if (!next) clearDeferredFollow();
    if (followingRef.current === next) return;
    followingRef.current = next;
    onFollowingChangeRef.current?.(next);
  }, [clearDeferredFollow]);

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
    clearDeferredFollow();
    const scrollHeight = scroller.scrollHeight;
    const clientHeight = scroller.clientHeight;
    const targetTop = Math.max(0, scrollHeight - clientHeight);
    lastScrollHeightRef.current = scrollHeight;
    lastClientHeightRef.current = clientHeight;
    if (behavior === "smooth") {
      programmaticUntilRef.current = performance.now() + 450;
      scroller.scrollTo({ top: scrollHeight, behavior: "smooth" });
      lastScrollTopRef.current = scroller.scrollTop;
    } else if (Math.abs(scroller.scrollTop - targetTop) > 0.5) {
      programmaticUntilRef.current = performance.now() + 90;
      scroller.scrollTop = targetTop;
      lastScrollTopRef.current = targetTop;
    } else {
      lastScrollTopRef.current = scroller.scrollTop;
    }
    updatePill(0, true);
  }, [clearDeferredFollow, scrollRef, updatePill]);

  // When growth/resize lands inside the brief upward-intent window while still following
  // at the bottom, coalesce one deferred catch-up once the window expires.
  const scheduleDeferredFollow = useCallback(() => {
    if (deferredFollowTimerRef.current !== null) return;
    const scrollerAtSchedule = scrollRef.current;
    if (!scrollerAtSchedule) return;
    const gen = sessionGenRef.current;
    const key = observeKeyRef.current;
    const scheduledTop = scrollerAtSchedule.scrollTop;
    const arm = () => {
      const delay = Math.max(1, Math.ceil(userIntentUpUntilRef.current - performance.now()) + 1);
      deferredFollowTimerRef.current = setTimeout(() => {
        deferredFollowTimerRef.current = null;
        if (sessionGenRef.current !== gen || observeKeyRef.current !== key || !followingRef.current || anchorRef.current) return;
        if (performance.now() <= userIntentUpUntilRef.current) {
          arm();
          return;
        }
        const scroller = scrollRef.current;
        if (!scroller) return;
        const distance = Math.max(0, scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight);
        if (distance <= 0.5) return;
        const baselineTop = Math.max(lastScrollTopRef.current, scheduledTop);
        if (scroller.scrollTop < baselineTop - BOTTOM_FOLLOW_THRESHOLD) {
          lastScrollTopRef.current = scroller.scrollTop;
          setFollowing(false);
          updatePill(distance, false);
          return;
        }
        scrollToTail("auto");
      }, delay);
    };
    arm();
  }, [scrollRef, scrollToTail, setFollowing, updatePill]);

  const pinToBottom = useCallback((behavior: ScrollBehavior = "auto") => {
    userIntentUpUntilRef.current = 0;
    suppressDetachUntilRef.current = 0;
    suppressAutoPinUntilRef.current = 0;
    anchorRef.current = null;
    setFollowing(true);
    scrollToTail(behavior);
  }, [scrollToTail, setFollowing]);

  const detach = useCallback(() => {
    setFollowing(false);
  }, [setFollowing]);

  const capturePrependAnchor = useCallback(() => {
    clearDeferredFollow();
    const scroller = scrollRef.current;
    if (!scroller) return;
    anchorRef.current = { height: scroller.scrollHeight, top: scroller.scrollTop };
  }, [clearDeferredFollow, scrollRef]);

  const reset = useCallback((pinned = true) => {
    sessionGenRef.current += 1;
    clearDeferredFollow();
    anchorRef.current = null;
    userIntentUpUntilRef.current = 0;
    programmaticUntilRef.current = 0;
    suppressDetachUntilRef.current = 0;
    suppressAutoPinUntilRef.current = 0;
    lastScrollTopRef.current = 0;
    lastClientHeightRef.current = null;
    lastScrollHeightRef.current = null;
    setFollowing(pinned);
    if (pillVisibleRef.current) {
      pillVisibleRef.current = false;
      onPillChangeRef.current?.(false);
    }
  }, [clearDeferredFollow, setFollowing]);

  const applyLayout = useCallback(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const anchor = anchorRef.current;
    if (anchor) {
      clearDeferredFollow();
      anchorRef.current = null;
      const scrollHeight = scroller.scrollHeight;
      const clientHeight = scroller.clientHeight;
      lastScrollHeightRef.current = scrollHeight;
      lastClientHeightRef.current = clientHeight;
      programmaticUntilRef.current = performance.now() + 90;
      const nextTop = Math.max(0, Math.min(anchor.top + (scrollHeight - anchor.height), Math.max(0, scrollHeight - clientHeight)));
      scroller.scrollTop = nextTop;
      lastScrollTopRef.current = nextTop;
      return;
    }
    if (followingRef.current) {
      if (performance.now() > userIntentUpUntilRef.current) {
        scrollToTail("auto");
      } else if (Math.max(0, scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight) > 0.5) {
        scheduleDeferredFollow();
      }
    }
  }, [clearDeferredFollow, scheduleDeferredFollow, scrollRef, scrollToTail]);

  const onScroll = useCallback(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const now = performance.now();
    const scrollTop = scroller.scrollTop;
    const scrollHeight = scroller.scrollHeight;
    const clientHeight = scroller.clientHeight;
    const distance = Math.max(0, scrollHeight - scrollTop - clientHeight);
    const prevTop = lastScrollTopRef.current;
    const prevClientHeight = lastClientHeightRef.current;
    const prevScrollHeight = lastScrollHeightRef.current;
    lastScrollTopRef.current = scrollTop;
    lastClientHeightRef.current = clientHeight;
    lastScrollHeightRef.current = scrollHeight;

    const viewportChanged = prevClientHeight !== null && Math.abs(clientHeight - prevClientHeight) > 0.5;
    const viewportGrew = prevClientHeight !== null && clientHeight > prevClientHeight + 0.5;
    const contentShrank = prevScrollHeight !== null && scrollHeight < prevScrollHeight - 0.5;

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
      // Keep bottom-follow anchored across keyboard/viewport resizes when the user did not scroll up.
      if (viewportChanged && !userUp) {
        suppressDetachUntilRef.current = now + 120;
        if (!atBottom && clientHeight > 0 && !anchorRef.current) {
          scrollToTail("auto");
        }
      } else if (!atBottom && (userUp || (movedUp && distance > 20 && now > suppressDetachUntilRef.current))) {
        setFollowing(false);
      }
    } else {
      // Keyboard dismiss or content shrink can clamp scrollTop to the bottom without user downward scroll.
      if (viewportGrew || contentShrank) {
        suppressAutoPinUntilRef.current = now + 120;
      }
      if (atBottom && (movedDown || (distance <= 1 && !movedUp && now > suppressAutoPinUntilRef.current))) {
        if (movedDown) userIntentUpUntilRef.current = 0;
        setFollowing(true);
      }
    }

    updatePill(distance, followingRef.current);
  }, [scrollRef, scrollToTail, setFollowing, updatePill]);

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
      else if (event.deltaY > 0) userIntentUpUntilRef.current = 0;
    };
    const onTouchStart = (event: TouchEvent) => {
      touchStartYRef.current = event.touches[0]?.clientY ?? null;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY;
      if (y === undefined) return;
      if (touchStartYRef.current !== null && y - touchStartYRef.current > 3) {
        markUp();
        touchStartYRef.current = y;
      } else if (touchStartYRef.current === null) {
        touchStartYRef.current = y;
      } else if (y < touchStartYRef.current) {
        if (touchStartYRef.current - y > 3) userIntentUpUntilRef.current = 0;
        touchStartYRef.current = y;
      }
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
      } else if (event.key === "PageDown" || event.key === "ArrowDown" || event.key === "End") {
        userIntentUpUntilRef.current = 0;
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

  useLayoutEffect(() => () => {
    sessionGenRef.current += 1;
    clearDeferredFollow();
  }, [observeKey, clearDeferredFollow]);

  // Keep pinned transcript at tail when descendants or viewport resize (images, composer height, streaming).
  useLayoutEffect(() => {
    const scroller = scrollRef.current;
    const content = contentRef.current;
    if (!scroller || !content || observeKey === null || typeof ResizeObserver === "undefined") return;

    lastClientHeightRef.current = null;
    lastScrollHeightRef.current = null;
    // Scroll events can record the new height before the resize callback runs.
    // Deduplicate resize deliveries against the previous delivery only.
    let observedClientHeight: number | null = null;
    let observedScrollHeight: number | null = null;
    const observer = new ResizeObserver(() => {
      const clientHeight = scroller.clientHeight;
      const scrollHeight = scroller.scrollHeight;
      const prevClientHeight = observedClientHeight;
      const prevScrollHeight = observedScrollHeight;
      if (clientHeight === prevClientHeight && scrollHeight === prevScrollHeight) return;
      observedClientHeight = clientHeight;
      observedScrollHeight = scrollHeight;
      lastClientHeightRef.current = clientHeight;
      lastScrollHeightRef.current = scrollHeight;
      if (clientHeight === 0 && scrollHeight === 0) return;

      const now = performance.now();
      const viewportChanged = prevClientHeight !== null && Math.abs(clientHeight - prevClientHeight) > 0.5;
      const viewportGrew = prevClientHeight !== null && clientHeight > prevClientHeight + 0.5;
      const contentShrank = prevScrollHeight !== null && scrollHeight < prevScrollHeight - 0.5;

      if (!anchorRef.current) {
        if (followingRef.current) {
          if (now > userIntentUpUntilRef.current) {
            if (viewportChanged) {
              suppressDetachUntilRef.current = now + 120;
            }
            scrollToTail("auto");
          } else if (Math.max(0, scrollHeight - scroller.scrollTop - clientHeight) > 0.5) {
            scheduleDeferredFollow();
          }
        } else {
          if (viewportGrew || contentShrank) {
            suppressAutoPinUntilRef.current = now + 120;
          }
          const distance = Math.max(0, scrollHeight - scroller.scrollTop - clientHeight);
          updatePill(distance, false);
        }
      }
      if (prevClientHeight !== null || prevScrollHeight !== null) {
        onResizeRef.current?.({ viewportChanged, following: followingRef.current });
      }
    });
    observer.observe(content);
    observer.observe(scroller);
    return () => observer.disconnect();
  }, [contentRef, observeKey, scheduleDeferredFollow, scrollRef, scrollToTail, updatePill]);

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
