const OVERLAY = "dialog, [role=dialog], [role=menu], [role=listbox], [popover], .modal-backdrop";
const CONTROL = "button, a[href], [role=button], summary";

/**
 * Closing a dialog or menu must leave the keyboard where it was. Most overlays unmount on close, which drops
 * focus on <body>, so remember the control that opened the overlay and hand focus back only when it was lost.
 */
export function installFocusReturn(doc: Document = document): () => void {
  let opener: HTMLElement | null = null;
  const settle = () => requestAnimationFrame(() => requestAnimationFrame(() => {
    if (doc.activeElement && doc.activeElement !== doc.body) return;
    if (opener?.isConnected && opener.getClientRects().length) opener.focus({ preventScroll: true });
  }));
  const onClick = (event: Event) => {
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    if (target.closest(OVERLAY)) settle();
    else opener = target.closest<HTMLElement>(CONTROL);
  };
  // Esc with nothing open must leave the focus alone: the last clicked button could be 停止, one Enter away.
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape" && [...doc.querySelectorAll(OVERLAY)].some((layer) => layer.getClientRects().length)) settle();
  };
  // Capture: overlays often stop propagation of the events they handle.
  doc.addEventListener("click", onClick, true);
  doc.addEventListener("keydown", onKeyDown, true);
  return () => {
    doc.removeEventListener("click", onClick, true);
    doc.removeEventListener("keydown", onKeyDown, true);
  };
}
