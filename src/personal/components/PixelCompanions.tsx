// Plush companions shared by the NexBot and NexAgent composers.
// React gently to idle breathing/blinking, pointer proximity gaze, streaming hops, turn completion,
// left-click pokes, and right-click quick-hide menu.
import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type CSSProperties, type MouseEvent as ReactMouseEvent } from "react";
import { createPortal } from "react-dom";
import { EyeOff, SlidersHorizontal } from "lucide-react";
import type { PlushId } from "../../../shared/personal-appearance";
import { plushArt, plushEyes } from "../../../shared/plush-art";

export const COMPANIONS_PREF_KEY = "nexbot.companions";
export const OPEN_GENERAL_SETTINGS_EVENT = "nex-open-general-settings";

const companionListeners = new Set<() => void>();

function readCompanionsEnabled(): boolean {
  if (typeof window === "undefined") return true;
  try {
    return window.localStorage.getItem(COMPANIONS_PREF_KEY) !== "0";
  } catch {
    return true;
  }
}

function subscribeCompanionsEnabled(listener: () => void): () => void {
  companionListeners.add(listener);
  const onStorage = (event: StorageEvent) => {
    if (event.key === null || event.key === COMPANIONS_PREF_KEY) listener();
  };
  if (typeof window !== "undefined") window.addEventListener("storage", onStorage);
  return () => {
    companionListeners.delete(listener);
    if (typeof window !== "undefined") window.removeEventListener("storage", onStorage);
  };
}

export function setCompanionsEnabled(enabled: boolean): void {
  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(COMPANIONS_PREF_KEY, enabled ? "1" : "0");
    } catch {
      // Storage may be unavailable in restricted contexts.
    }
  }
  for (const listener of companionListeners) listener();
}

export function useCompanionsEnabled(): boolean {
  return useSyncExternalStore(subscribeCompanionsEnabled, readCompanionsEnabled, () => true);
}

export function openGeneralSettings(): void {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(OPEN_GENERAL_SETTINGS_EVENT));
  }
}

export interface PixelCompanionsProps {
  running?: boolean;
  celebrateNonce?: number;
  /** False while hidden behind scroll/minimized pills, terminal view, or an inactive pane. */
  active?: boolean;
}

const PLUSH_ROSTER: readonly { id: PlushId; slot: 1 | 2 | 3 | 4 }[] = [
  { id: "apricot", slot: 1 },
  { id: "iris", slot: 2 },
  { id: "petal", slot: 3 },
  { id: "slate", slot: 4 },
];

const PET_SIZE = 30;
const JUMP_DURATION_MS = 1120;
const CELEBRATE_STAGGER_MS = 90;
const GAZE_RADIUS_PX = 210;
const WIDE_COMPANIONS_QUERY = "(min-width: 1024px)";

interface PetBurst {
  nonce: number;
  active: boolean;
  delayMs: number;
}

type BurstMap = Record<PlushId, PetBurst>;

function initialBursts(): BurstMap {
  return {
    blue: { nonce: 0, active: false, delayMs: 0 },
    green: { nonce: 0, active: false, delayMs: 0 },
    apricot: { nonce: 0, active: false, delayMs: 0 },
    iris: { nonce: 0, active: false, delayMs: 0 },
    petal: { nonce: 0, active: false, delayMs: 0 },
    slate: { nonce: 0, active: false, delayMs: 0 },
  };
}

function readReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  try {
    return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  } catch {
    return false;
  }
}

function readWideViewport(): boolean {
  if (typeof window === "undefined") return true;
  if (typeof window.matchMedia === "function") {
    try {
      return window.matchMedia(WIDE_COMPANIONS_QUERY).matches;
    } catch {
      // Fall back to innerWidth below.
    }
  }
  return window.innerWidth >= 1024;
}

const UNDO_TOAST_MS = 4500;
const CTX_MENU_WIDTH = 176;
const CTX_MENU_HEIGHT = 112;

export function PixelCompanions({ running = false, celebrateNonce = 0, active = true }: PixelCompanionsProps) {
  const enabled = useCompanionsEnabled();
  const rootRef = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuOpener = useRef<HTMLElement | null>(null);
  const timersRef = useRef<Partial<Record<PlushId, ReturnType<typeof setTimeout>>>>({});
  const undoTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const [bursts, setBursts] = useState<BurstMap>(initialBursts);
  const [visible, setVisible] = useState(() => (typeof document === "undefined" ? true : !document.hidden));
  const [reducedMotion, setReducedMotion] = useState(readReducedMotion);
  const [wideEnough, setWideEnough] = useState(readWideViewport);
  const [menuPos, setMenuPos] = useState<{ left: number; top: number } | null>(null);
  const [undoVisible, setUndoVisible] = useState(false);
  const [portalHost, setPortalHost] = useState<HTMLElement | null>(null);

  const shown = enabled && active && visible && wideEnough;
  const canAnimate = shown && !reducedMotion;
  const canAnimateRef = useRef(canAnimate);
  canAnimateRef.current = canAnimate;

  useEffect(() => {
    if (enabled) {
      setUndoVisible(false);
      if (undoTimerRef.current !== undefined) {
        clearTimeout(undoTimerRef.current);
        undoTimerRef.current = undefined;
      }
    } else {
      setMenuPos(null);
    }
  }, [enabled]);

  useEffect(() => () => {
    if (undoTimerRef.current !== undefined) clearTimeout(undoTimerRef.current);
  }, []);

  useEffect(() => {
    if (menuPos) menuRef.current?.querySelector<HTMLElement>("[role=menuitem]")?.focus({ preventScroll: true });
  }, [menuPos]);

  useEffect(() => {
    if (!menuPos) return;
    const dismiss = () => {
      const opener = menuOpener.current;
      setMenuPos(null);
      // Wait for the pointer's default action so a click on another field keeps its focus.
      requestAnimationFrame(() => {
        if (!menuRef.current && document.activeElement === document.body && opener?.isConnected) {
          opener.focus({ preventScroll: true });
        }
      });
    };
    const onPointerDown = (event: PointerEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) dismiss();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        dismiss();
      }
    };
    const close = () => setMenuPos(null);
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("blur", close);
    window.addEventListener("scroll", close, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("blur", close);
      window.removeEventListener("scroll", close, true);
    };
  }, [menuPos]);

  const handleContextMenu = useCallback((event: ReactMouseEvent<HTMLDivElement>) => {
    event.preventDefault();
    event.stopPropagation();
    const focused = document.activeElement;
    if (!menuRef.current?.contains(focused)) menuOpener.current = focused instanceof HTMLElement ? focused : null;
    const host = (rootRef.current?.closest(".workspace-stage") as HTMLElement | null) ?? document.body;
    setPortalHost(host);
    const left = Math.max(12, Math.min(event.clientX, window.innerWidth - CTX_MENU_WIDTH - 12));
    const top = Math.max(12, Math.min(event.clientY - CTX_MENU_HEIGHT - 6, window.innerHeight - CTX_MENU_HEIGHT - 12));
    setMenuPos({ left: Math.round(left), top: Math.round(top) });
  }, []);

  const hideFromMenu = useCallback(() => {
    const host = (rootRef.current?.closest(".workspace-stage") as HTMLElement | null) ?? portalHost ?? document.body;
    setPortalHost(host);
    setMenuPos(null);
    setCompanionsEnabled(false);
    setUndoVisible(true);
    if (undoTimerRef.current !== undefined) clearTimeout(undoTimerRef.current);
    undoTimerRef.current = setTimeout(() => {
      undoTimerRef.current = undefined;
      setUndoVisible(false);
    }, UNDO_TOAST_MS);
  }, [portalHost]);

  const undoHide = useCallback(() => {
    if (undoTimerRef.current !== undefined) {
      clearTimeout(undoTimerRef.current);
      undoTimerRef.current = undefined;
    }
    setUndoVisible(false);
    setCompanionsEnabled(true);
  }, []);

  const openSettingsFromPet = useCallback(() => {
    setMenuPos(null);
    setUndoVisible(false);
    if (undoTimerRef.current !== undefined) {
      clearTimeout(undoTimerRef.current);
      undoTimerRef.current = undefined;
    }
    openGeneralSettings();
  }, []);

  useEffect(() => {
    const onVisibility = () => setVisible(!document.hidden);
    onVisibility();
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, []);

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(prefers-reduced-motion: reduce)");
    const onChange = () => setReducedMotion(mq.matches);
    onChange();
    mq.addEventListener?.("change", onChange);
    return () => mq.removeEventListener?.("change", onChange);
  }, []);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onChange = () => setWideEnough(readWideViewport());
    const mq = typeof window.matchMedia === "function" ? window.matchMedia(WIDE_COMPANIONS_QUERY) : null;
    onChange();
    mq?.addEventListener?.("change", onChange);
    window.addEventListener("resize", onChange);
    return () => {
      mq?.removeEventListener?.("change", onChange);
      window.removeEventListener("resize", onChange);
    };
  }, []);

  const clearTimers = useCallback(() => {
    const timers = timersRef.current;
    for (const key of Object.keys(timers) as PlushId[]) {
      const timer = timers[key];
      if (timer !== undefined) {
        clearTimeout(timer);
        delete timers[key];
      }
    }
  }, []);

  useEffect(() => clearTimers, [clearTimers]);

  useEffect(() => {
    if (canAnimate) return;
    clearTimers();
    setBursts((prev) => {
      let changed = false;
      for (const { id } of PLUSH_ROSTER) {
        if (prev[id].active) {
          changed = true;
          break;
        }
      }
      if (!changed) return prev;
      const next = { ...prev };
      for (const { id } of PLUSH_ROSTER) {
        if (next[id].active) next[id] = { ...next[id], active: false, delayMs: 0 };
      }
      return next;
    });
  }, [canAnimate, clearTimers]);

  const triggerPet = useCallback((id: PlushId, delayMs = 0) => {
    if (!canAnimateRef.current) return;
    const existing = timersRef.current[id];
    if (existing !== undefined) clearTimeout(existing);
    setBursts((prev) => ({
      ...prev,
      [id]: { nonce: prev[id].nonce + 1, active: true, delayMs },
    }));
    timersRef.current[id] = setTimeout(() => {
      delete timersRef.current[id];
      setBursts((prev) => ({
        ...prev,
        [id]: prev[id].active ? { ...prev[id], active: false, delayMs: 0 } : prev[id],
      }));
    }, JUMP_DURATION_MS + delayMs);
  }, []);

  const previousCelebrate = useRef(celebrateNonce);
  useEffect(() => {
    if (celebrateNonce && previousCelebrate.current !== celebrateNonce && canAnimate) {
      PLUSH_ROSTER.forEach(({ id }, index) => triggerPet(id, index * CELEBRATE_STAGGER_MS));
    }
    previousCelebrate.current = celebrateNonce;
  }, [celebrateNonce, canAnimate, triggerPet]);

  useEffect(() => {
    const root = rootRef.current;
    if (!root || !canAnimate) return;
    const area = root.closest<HTMLElement>(".composer-area, .cli-pane") ?? root.parentElement;
    if (!area) return;

    const gazes = [...root.querySelectorAll<HTMLElement>(".na-pet-gaze")];
    if (!gazes.length) return;

    let pointerX = 0;
    let pointerY = 0;
    let frame = 0;
    let gazing = false;

    const clearGaze = () => {
      if (!gazing) return;
      gazing = false;
      for (const gaze of gazes) gaze.style.removeProperty("--gaze");
    };

    const look = () => {
      frame = 0;
      if (root.closest('[data-motion="off"]')) {
        clearGaze();
        return;
      }
      // Read phase: measure container and all eye boxes together before mutating styles.
      const group = root.getBoundingClientRect();
      if (group.width === 0 || group.height === 0) {
        clearGaze();
        return;
      }
      const nearX = pointerX >= group.left - GAZE_RADIUS_PX && pointerX <= group.right + GAZE_RADIUS_PX;
      const nearY = pointerY >= group.top - GAZE_RADIUS_PX && pointerY <= group.bottom + GAZE_RADIUS_PX;
      if (!nearX || !nearY) {
        clearGaze();
        return;
      }
      const rects = gazes.map((gaze) => gaze.getBoundingClientRect());
      // Write phase: apply all computed --gaze offsets without interleaving layout reads.
      gazing = true;
      for (let i = 0; i < gazes.length; i++) {
        const rect = rects[i]!;
        const dx = pointerX - (rect.left + rect.width / 2);
        const dy = pointerY - (rect.top + rect.height / 2);
        const distance = Math.max(24, Math.hypot(dx, dy));
        gazes[i]!.style.setProperty(
          "--gaze",
          `${((11 * dx) / distance).toFixed(2)}% ${((12 * dy) / distance).toFixed(2)}%`,
        );
      }
    };

    const onPointerMove = (event: PointerEvent) => {
      if (event.pointerType === "touch") return;
      pointerX = event.clientX;
      pointerY = event.clientY;
      if (!frame) frame = requestAnimationFrame(look);
    };

    const reset = () => {
      if (frame) {
        cancelAnimationFrame(frame);
        frame = 0;
      }
      clearGaze();
    };

    area.addEventListener("pointermove", onPointerMove, { passive: true });
    area.addEventListener("pointerleave", reset);
    window.addEventListener("blur", reset);
    return () => {
      reset();
      area.removeEventListener("pointermove", onPointerMove);
      area.removeEventListener("pointerleave", reset);
      window.removeEventListener("blur", reset);
    };
  }, [canAnimate]);

  const host = portalHost ?? (typeof document !== "undefined" ? document.body : null);

  const undoToast = !enabled && undoVisible && host ? createPortal(
    <div className="na-pet-undo-toast" role="status" aria-live="polite">
      <span>已隐藏桌宠</span>
      <button type="button" className="na-pet-toast-undo" onClick={undoHide}>撤销</button>
      <button type="button" className="na-pet-toast-link" onClick={openSettingsFromPet}>通用设置</button>
    </div>,
    host,
  ) : null;

  if (!enabled) return undoToast;

  const contextMenu = menuPos && host ? createPortal(
    <div
      ref={menuRef}
      className="na-pet-ctx-menu"
      role="menu"
      aria-label="桌宠菜单"
      style={{ left: menuPos.left, top: menuPos.top }}
    >
      <div className="na-pet-ctx-head">输入框桌宠</div>
      <button type="button" className="na-pet-ctx-item is-danger" role="menuitem" onClick={hideFromMenu}>
        <EyeOff size={14} aria-hidden="true"/>
        <span>隐藏桌宠</span>
      </button>
      <div className="na-pet-ctx-sep" role="separator"/>
      <button type="button" className="na-pet-ctx-item" role="menuitem" onClick={openSettingsFromPet}>
        <SlidersHorizontal size={14} aria-hidden="true"/>
        <span>通用设置…</span>
      </button>
    </div>,
    host,
  ) : null;

  return (
    <>
      <div
        ref={rootRef}
        className="na-pets"
        data-running={running ? "1" : "0"}
        data-visible={shown ? "1" : "0"}
        onMouseDown={(event) => event.preventDefault()}
        onContextMenu={handleContextMenu}
        aria-hidden="true"
      >
        {wideEnough && PLUSH_ROSTER.map(({ id, slot }) => {
          const art = plushArt[id];
          const burst = bursts[id];
          const eyeWidth = PET_SIZE <= 36 ? art.width * 1.11 : art.width;
          const eyesStyle = {
            left: `${art.x}%`,
            top: `${art.y}%`,
            width: `${eyeWidth}%`,
            "--tilt": `${art.tilt}deg`,
          } as CSSProperties;
          const petStyle = {
            "--pet-tint": art.tint,
            "--pet-delay": `${burst.delayMs}ms`,
          } as CSSProperties;
          const jumpParity = burst.active && canAnimate ? (burst.nonce % 2 === 0 ? "even" : "odd") : undefined;

          return (
            <button
              key={id}
              type="button"
              tabIndex={-1}
              className={`na-pet na-pet-${slot}`}
              data-plush={id}
              data-jump={jumpParity}
              style={petStyle}
              onClick={() => triggerPet(id, 0)}
            >
              {burst.active && canAnimate ? (
                <span key={`${id}-${burst.nonce}`} className="na-pet-plus">
                  ✦
                </span>
              ) : null}
              <span className="na-pet-body">
                <img className="na-pet-coat" src={`/companions/plush/${id}.webp`} alt="" draggable={false} />
                <span className="na-pet-eyes" style={eyesStyle}>
                  <span className="na-pet-gaze">
                    <img className="na-pet-eyes-img" src={`/companions/plush/${plushEyes(id)}.webp`} alt="" draggable={false} />
                  </span>
                </span>
              </span>
            </button>
          );
        })}
      </div>
      {contextMenu}
    </>
  );
}
