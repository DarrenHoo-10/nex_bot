import { useEffect, useRef, type ReactNode } from "react";
import { onScreen } from "./overlay";

const CONTROLS = 'button:not(:disabled), a[href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), details > summary:first-of-type, [tabindex="0"]';

/** Focus moves into the sheet when it opens (unless a field took it) and Tab stays inside.
 *  Sheets that replace each other pass a name, so each one takes the focus. */
export function useModalFocus(open: boolean | string, sheet: { current: HTMLElement | null }) {
  useEffect(() => {
    if (!open) return;
    const node = sheet.current;
    if (node && !node.contains(document.activeElement)) node.focus({ preventScroll: true });
    const trap = (event: KeyboardEvent) => {
      const root = sheet.current;
      if (event.key !== "Tab" || !root || !onScreen(root) || root.closest("[inert]") || document.querySelector("dialog[open]")) return;
      const controls = [...root.querySelectorAll<HTMLElement>(CONTROLS)].filter((item) =>
        item.tabIndex >= 0 && !item.matches(":disabled") && !item.closest("[inert]") && onScreen(item) && item.getClientRects().length);
      if (!controls.length) return;
      const first = controls[0], last = controls.at(-1), current = document.activeElement;
      if (!root.contains(current) || (event.shiftKey && (current === first || current === root))) { event.preventDefault(); (event.shiftKey ? last : first)?.focus(); }
      else if (!event.shiftKey && current === last) { event.preventDefault(); first?.focus(); }
    };
    document.addEventListener("keydown", trap);
    return () => document.removeEventListener("keydown", trap);
  }, [open, sheet]);
}

/** The backdrop and frame for a dialog body. Esc presses the body's own close button, so both ways out do the same. */
export function ModalLayer({ onClose, children }: { onClose(): void; children: ReactNode }) {
  const sheet = useRef<HTMLDivElement>(null);
  useModalFocus(true, sheet);
  return <div className="modal-backdrop" onKeyDown={(event) => {
    if (event.key !== "Escape" || event.nativeEvent.isComposing) return;
    const button = sheet.current?.querySelector<HTMLButtonElement>('.modal-heading button[aria-label^="关闭"]');
    if (!button) onClose();
    else if (!button.disabled) button.click();
  }}>
    <div ref={sheet} className="modal" role="dialog" aria-modal="true" tabIndex={-1}>{children}</div>
  </div>;
}
