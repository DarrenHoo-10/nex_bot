// Plush companions shared by the NexBot and NexAgent composers.
// React gently to idle breathing/blinking, pointer proximity gaze, streaming hops, turn completion, and clicks.
import { useCallback, useEffect, useRef, useState, type CSSProperties } from "react";
import type { PlushId } from "../../../shared/personal-appearance";
import { plushArt, plushEyes } from "../../../shared/plush-art";

export interface PixelCompanionsProps {
  running?: boolean;
  celebrateNonce?: number;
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

export function PixelCompanions({ running = false, celebrateNonce = 0 }: PixelCompanionsProps) {
  const rootRef = useRef<HTMLDivElement>(null);
  const timersRef = useRef<Partial<Record<PlushId, ReturnType<typeof setTimeout>>>>({});
  const [bursts, setBursts] = useState<BurstMap>(initialBursts);
  const [visible, setVisible] = useState(() => (typeof document === "undefined" ? true : !document.hidden));
  const [reducedMotion, setReducedMotion] = useState(readReducedMotion);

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
    const timers = timersRef.current;
    return () => {
      for (const key of Object.keys(timers) as PlushId[]) {
        const timer = timers[key];
        if (timer !== undefined) clearTimeout(timer);
      }
    };
  }, []);

  const triggerPet = useCallback((id: PlushId, delayMs = 0) => {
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
    if (celebrateNonce && previousCelebrate.current !== celebrateNonce) {
      PLUSH_ROSTER.forEach(({ id }, index) => triggerPet(id, index * CELEBRATE_STAGGER_MS));
    }
    previousCelebrate.current = celebrateNonce;
  }, [celebrateNonce, triggerPet]);

  useEffect(() => {
    const root = rootRef.current;
    if (!root || reducedMotion || !visible) return;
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
      gazing = true;
      for (const gaze of gazes) {
        const rect = gaze.getBoundingClientRect();
        const dx = pointerX - (rect.left + rect.width / 2);
        const dy = pointerY - (rect.top + rect.height / 2);
        const distance = Math.max(24, Math.hypot(dx, dy));
        gaze.style.setProperty("--gaze", `${((11 * dx) / distance).toFixed(2)}% ${((12 * dy) / distance).toFixed(2)}%`);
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
  }, [reducedMotion, visible]);

  return (
    <div
      ref={rootRef}
      className="na-pets"
      data-running={running ? "1" : "0"}
      data-visible={visible ? "1" : "0"}
      onMouseDown={(event) => event.preventDefault()}
      aria-hidden="true"
    >
      {PLUSH_ROSTER.map(({ id, slot }) => {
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
        const jumpParity = burst.active ? (burst.nonce % 2 === 0 ? "even" : "odd") : undefined;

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
            title={`逗逗${art.name}`}
          >
            {burst.active && !reducedMotion ? (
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
  );
}
