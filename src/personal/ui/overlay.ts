import { useEffect, useRef } from "react";

/** False once a page or pane around the element is hidden: a card nobody can see must not answer keys. */
export function onScreen(element: Element | null | undefined): boolean {
  if (!element?.isConnected) return false;
  return typeof element.checkVisibility !== "function" || element.checkVisibility();
}

/** Esc closes an open menu wherever the focus is; focus-return.ts hands the focus back. */
export function useEscape(open: boolean, close: () => void) {
  const latest = useRef(close);
  latest.current = close;
  useEffect(() => {
    if (!open) return;
    const key = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      latest.current();
    };
    document.addEventListener("keydown", key, true);
    return () => document.removeEventListener("keydown", key, true);
  }, [open]);
}
