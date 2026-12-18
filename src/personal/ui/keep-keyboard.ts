const NON_TEXT_INPUT_TYPES = new Set([
  "button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit",
]);
const EDITABLE_OR_NATIVE = 'textarea, input, select, option, [contenteditable="true"], [contenteditable=""], [contenteditable="plaintext-only"]';
const installed = new WeakSet<Document>();

export function isTextInput(node: Element | null | undefined): node is HTMLElement {
  if (!(node instanceof HTMLElement)) return false;
  if (node.isContentEditable) return true;
  if (node instanceof HTMLTextAreaElement) return !node.disabled && !node.readOnly;
  if (node instanceof HTMLInputElement) {
    return !node.disabled && !node.readOnly && !NON_TEXT_INPUT_TYPES.has(node.type.toLowerCase());
  }
  return false;
}

export function isTouchKeyboardDevice(doc: Document = document): boolean {
  if (doc.documentElement?.dataset.platform === "android") return true;
  return Boolean(doc.defaultView?.matchMedia?.("(pointer: coarse)")?.matches);
}

export function shouldPreserveKeyboard(doc: Document = document, recentTouch = false): boolean {
  return (recentTouch || isTouchKeyboardDevice(doc)) && isTextInput(doc.activeElement);
}

/**
 * On touch devices, tapping non-editable UI (such as the composer `+` button, popover items,
 * or the transcript background) dispatches a compatibility `mousedown` that blurs the active
 * text field and dismisses the soft keyboard. Preventing default on that `mousedown` keeps
 * the IME open without blocking touch scrolling or `click` handlers; the user still dismisses
 * the keyboard explicitly through the OS control.
 */
export function installKeepKeyboard(doc: Document = document): void {
  if (installed.has(doc)) return;
  installed.add(doc);
  let lastTouchAt = 0;
  const markTouch = () => { lastTouchAt = Date.now(); };
  const onPointerDown = (event: PointerEvent) => {
    if (event.pointerType === "touch") lastTouchAt = Date.now();
  };
  const onMouseDown = (event: MouseEvent) => {
    if (event.button !== 0) return;
    if (!shouldPreserveKeyboard(doc, Date.now() - lastTouchAt < 1000)) return;
    const raw = event.target;
    const target = raw instanceof Element ? raw : raw instanceof Node ? raw.parentElement : null;
    if (!target) return;
    if (target.closest(EDITABLE_OR_NATIVE)) return;
    const label = target.closest("label");
    if (label?.control && label.control !== doc.activeElement && isTextInput(label.control)) return;
    event.preventDefault();
  };
  doc.addEventListener("touchstart", markTouch, { capture: true, passive: true });
  doc.addEventListener("pointerdown", onPointerDown, { capture: true, passive: true });
  doc.addEventListener("mousedown", onMouseDown, true);
}
