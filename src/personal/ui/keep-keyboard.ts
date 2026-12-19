const NON_TEXT_INPUT_TYPES = new Set([
  "button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit",
]);
const EDITABLE_OR_NATIVE = 'textarea, input, select, option, [contenteditable="true"], [contenteditable=""], [contenteditable="plaintext-only"]';
const KEEP_KEYBOARD_ZONE = [
  ".message-composer",
  ".cli-composer",
  "[popover]",
  ".composer-popover",
  ".na-compose-pop",
  ".na-add-menu",
  ".na-model-menu",
  ".model-menu",
  ".cli-term-keybar",
  ".terminal-keybar",
].join(", ");
const TRANSCRIPT_BLANK_ZONE = ".cli-transcript, .na-new-body, .transcript";
const TOUCH_IGNORE_TARGET = [
  EDITABLE_OR_NATIVE,
  KEEP_KEYBOARD_ZONE,
  "button",
  "a[href]",
  "summary",
  "label",
  '[role="button"]',
  '[role="link"]',
  '[role="menuitem"]',
  '[role="menuitemradio"]',
  '[role="option"]',
  '[role="tab"]',
  '[role="slider"]',
  '[role="switch"]',
  '[role="checkbox"]',
  '[role="radio"]',
  '[role="menu"]',
  '[role="listbox"]',
].join(", ");
const TAP_MAX_MOVE_PX = 10;
const TAP_MAX_DURATION_MS = 450;
const SWIPE_DOWN_MIN_PX = 12;
const installed = new WeakSet<Document>();

interface TouchDismissState {
  id: number;
  startX: number;
  startY: number;
  startedAt: number;
  maxDist: number;
  targetInput: HTMLElement;
  lockedHorizontal: boolean;
  dismissed: boolean;
}

function resolveElement(raw: EventTarget | null): Element | null {
  return raw instanceof Element ? raw : raw instanceof Node ? raw.parentElement : null;
}

function isInKeepKeyboardZone(target: Element): boolean {
  const keepZone = target.closest(KEEP_KEYBOARD_ZONE);
  if (!keepZone) return false;
  const blankZone = target.closest(TRANSCRIPT_BLANK_ZONE);
  if (blankZone && keepZone.contains(blankZone)) return false;
  return true;
}

function hasActiveTranscriptSelection(doc: Document, activeInput: HTMLElement): boolean {
  const selection = doc.defaultView?.getSelection?.();
  if (!selection || selection.isCollapsed || selection.toString().length === 0) return false;
  if (selection.anchorNode && activeInput.contains(selection.anchorNode)) return false;
  return true;
}

function findTouchById(list: TouchList, id: number): Touch | null {
  for (let i = 0; i < list.length; i += 1) {
    const item = list.item(i);
    if (item && item.identifier === id) return item;
  }
  return null;
}

function blurActiveInput(doc: Document, expected: HTMLElement): void {
  const active = doc.activeElement;
  if (active === expected && isTextInput(active)) {
    active.blur();
  }
}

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
 * On touch devices, tapping composer controls or composer popovers (such as the `+` button,
 * popover items, or terminal keybar) dispatches a compatibility `mousedown` that blurs the active
 * text field. Preventing default only inside those composer/popover zones keeps the IME open
 * while allowing taps or downward swipes on blank transcript areas to dismiss the keyboard
 * cleanly without clearing the draft.
 */
export function installKeepKeyboard(doc: Document = document): void {
  if (installed.has(doc)) return;
  installed.add(doc);
  let lastTouchAt = 0;
  let touchState: TouchDismissState | null = null;

  const onPointerDown = (event: PointerEvent) => {
    if (event.pointerType === "touch") lastTouchAt = Date.now();
  };

  const onMouseDown = (event: MouseEvent) => {
    if (event.button !== 0) return;
    if (!shouldPreserveKeyboard(doc, Date.now() - lastTouchAt < 1000)) return;
    const target = resolveElement(event.target);
    if (!target) return;
    if (target.closest(EDITABLE_OR_NATIVE)) return;
    const label = target.closest("label");
    if (label?.control && label.control !== doc.activeElement && isTextInput(label.control)) return;
    if (!isInKeepKeyboardZone(target)) return;
    event.preventDefault();
  };

  const onTouchStart = (event: TouchEvent) => {
    lastTouchAt = Date.now();
    touchState = null;
    if (event.touches.length !== 1) return;
    const active = doc.activeElement;
    if (!isTextInput(active)) return;
    const target = resolveElement(event.target);
    if (!target || target.closest(TOUCH_IGNORE_TARGET)) return;
    const point = event.touches[0];
    if (!point) return;
    touchState = {
      id: point.identifier,
      startX: point.clientX,
      startY: point.clientY,
      startedAt: lastTouchAt,
      maxDist: 0,
      targetInput: active,
      lockedHorizontal: false,
      dismissed: false,
    };
  };

  const onTouchMove = (event: TouchEvent) => {
    if (!touchState || touchState.dismissed) return;
    if (event.touches.length !== 1) {
      touchState = null;
      return;
    }
    const point = findTouchById(event.touches, touchState.id);
    if (!point) return;
    const dx = point.clientX - touchState.startX;
    const dy = point.clientY - touchState.startY;
    const dist = Math.hypot(dx, dy);
    if (dist > touchState.maxDist) touchState.maxDist = dist;
    if (touchState.lockedHorizontal) return;
    if (Math.abs(dx) > SWIPE_DOWN_MIN_PX && Math.abs(dx) >= Math.abs(dy)) {
      touchState.lockedHorizontal = true;
      return;
    }
    if (dy > SWIPE_DOWN_MIN_PX && dy > Math.abs(dx)) {
      touchState.dismissed = true;
      blurActiveInput(doc, touchState.targetInput);
    }
  };

  const onTouchEnd = (event: TouchEvent) => {
    const current = touchState;
    if (!current) return;
    const point = findTouchById(event.changedTouches, current.id);
    if (!point) return;
    touchState = null;
    if (current.dismissed) return;
    if (Date.now() - current.startedAt > TAP_MAX_DURATION_MS) return;
    const dx = point.clientX - current.startX;
    const dy = point.clientY - current.startY;
    const endDist = Math.hypot(dx, dy);
    if (Math.max(current.maxDist, endDist) >= TAP_MAX_MOVE_PX) return;
    if (hasActiveTranscriptSelection(doc, current.targetInput)) return;
    blurActiveInput(doc, current.targetInput);
  };

  const onTouchCancel = () => {
    touchState = null;
  };

  doc.addEventListener("touchstart", onTouchStart, { capture: true, passive: true });
  doc.addEventListener("touchmove", onTouchMove, { capture: true, passive: true });
  doc.addEventListener("touchend", onTouchEnd, { capture: true, passive: true });
  doc.addEventListener("touchcancel", onTouchCancel, { capture: true, passive: true });
  doc.addEventListener("pointerdown", onPointerDown, { capture: true, passive: true });
  doc.addEventListener("mousedown", onMouseDown, true);
}
