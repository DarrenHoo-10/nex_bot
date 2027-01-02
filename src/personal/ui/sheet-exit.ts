import { useLayoutEffect, type RefObject } from "react";
import { prefersReducedMotion } from "./motion";

/** A bottom sheet leaves the way it came. React removes it at once, so a copy slides out in its place. */
export function useSheetExit(backdrop: RefObject<HTMLElement | null>, sheet: string) {
  useLayoutEffect(() => {
    const node = backdrop.current;
    return () => {
      if (!node?.isConnected || prefersReducedMotion() || typeof node.animate !== "function" || !window.matchMedia("(max-width: 720px)").matches) return;
      const copy = node.cloneNode(true) as HTMLElement, panel = copy.querySelector<HTMLElement>(sheet);
      if (!panel) return;
      copy.inert = true;
      copy.setAttribute("aria-hidden", "true");
      copy.style.animation = panel.style.animation = "none";
      node.parentElement?.append(copy);
      const options = { duration: 320, easing: "cubic-bezier(.32, .72, 0, 1)", fill: "forwards" as const };
      const anim = panel.animate([{ transform: "none" }, { transform: "translateY(calc(100% + 20px))" }], options);
      copy.animate([{}, { backgroundColor: "transparent" }], options);
      const done = () => { window.clearTimeout(timer); copy.remove(); };
      const timer = window.setTimeout(done, 350);
      anim.finished.then(done, done);
    };
  }, [backdrop, sheet]);
}
