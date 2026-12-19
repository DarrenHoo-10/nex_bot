/** Suppress subpixel DPR rounding jitter (under half a CSS pixel) without delaying real resizes. */
const HEIGHT_EPSILON_PX = 0.5;

/** Publishes the real viewport height as `--nex-vh`; see scripts/android-viewport.mjs for why. */
export function installViewportHeight(
  host: Pick<Window, "innerHeight" | "addEventListener"> & {
    removeEventListener?: Window["removeEventListener"];
    requestAnimationFrame?: Window["requestAnimationFrame"];
    cancelAnimationFrame?: Window["cancelAnimationFrame"];
    visualViewport?: (Pick<VisualViewport, "height" | "addEventListener"> & {
      removeEventListener?: VisualViewport["removeEventListener"];
    }) | null;
  },
  root: Pick<HTMLElement, "style">,
): () => void {
  let lastHeight = 0;
  let rafId: number | null = null;
  const readHeight = () => host.visualViewport?.height || host.innerHeight;
  const apply = () => {
    const height = readHeight();
    if (height > 0 && (lastHeight === 0 || Math.abs(height - lastHeight) >= HEIGHT_EPSILON_PX)) {
      lastHeight = height;
      root.style.setProperty("--nex-vh", `${height / 100}px`);
    }
  };
  const schedule = () => {
    const height = readHeight();
    if (!(height > 0)) return;
    if (lastHeight === 0) {
      apply();
      return;
    }
    if (Math.abs(height - lastHeight) < HEIGHT_EPSILON_PX) return;
    // Coalesce window and visualViewport resizes into the same frame's rAF (runs before layout/paint).
    if (typeof host.requestAnimationFrame === "function") {
      if (rafId !== null) return;
      rafId = host.requestAnimationFrame(() => {
        rafId = null;
        apply();
      });
      return;
    }
    apply();
  };
  apply();
  host.addEventListener("resize", schedule);
  host.visualViewport?.addEventListener("resize", schedule);
  // The first layout can finish after the module runs.
  host.addEventListener("load", schedule);
  return () => {
    if (rafId !== null) {
      host.cancelAnimationFrame?.(rafId);
      rafId = null;
    }
    host.removeEventListener?.("resize", schedule);
    host.visualViewport?.removeEventListener?.("resize", schedule);
    host.removeEventListener?.("load", schedule);
  };
}
