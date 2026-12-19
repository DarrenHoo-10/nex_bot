const NON_TEXT_INPUT_TYPES = new Set([
  "button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit",
]);
const EDITABLE_OR_NATIVE = 'textarea, input, select, option, [contenteditable="true"], [contenteditable=""], [contenteditable="plaintext-only"]';
const CHAT_COMPOSER_ZONE = [
  ".message-composer",
  ".cli-composer",
  ".group-compose",
].join(", ");
const CHAT_CONTENT_ZONE = [
  ".cli-transcript",
  ".na-new-body",
  ".na-side-blank",
  ".transcript",
  ".group-history",
].join(", ");
const CHAT_PANEL_CONTAINER = [
  ".cli-pane",
  ".na-side",
  ".group-chat",
  "main",
].join(", ");
const KEEP_KEYBOARD_ZONE = [
  ".message-composer",
  ".cli-composer",
  ".group-compose",
  ".na-new-options",
  ".na-new-status",
  ".na-composer-dock",
  ".composer-dock",
  "[popover]",
  ".composer-popover",
  ".na-compose-pop",
  ".na-add-menu",
  ".na-model-menu",
  ".model-menu",
  ".cli-term-keybar",
  ".terminal-keybar",
  "[data-keep-keyboard]",
].join(", ");
const KEEP_KEYBOARD_CONTROL = [
  "button",
  "summary",
  "a[href]",
  '[role="button"]',
  '[role="link"]',
  '[role="menuitem"]',
  '[role="menuitemradio"]',
  '[role="option"]',
  '[role="tab"]',
  '[role="switch"]',
  "[data-keep-keyboard]",
].join(", ");
const SWIPE_IGNORE_TARGET = [
  EDITABLE_OR_NATIVE,
  KEEP_KEYBOARD_ZONE,
  '[role="slider"]',
].join(", ");
const TAP_IGNORE_TARGET = [
  SWIPE_IGNORE_TARGET,
  KEEP_KEYBOARD_CONTROL,
  "label",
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
  allowTapDismiss: boolean;
  lockedHorizontal: boolean;
  dismissed: boolean;
}

function resolveElement(raw: EventTarget | null): Element | null {
  return raw instanceof Element ? raw : raw instanceof Node ? raw.parentElement : null;
}

function resolveChatPanel(node: Element | null): Element | null {
  return node?.closest(CHAT_PANEL_CONTAINER) ?? null;
}

function isInKeepKeyboardZone(target: Element): boolean {
  const keepZone = target.closest(KEEP_KEYBOARD_ZONE);
  if (!keepZone) return false;
  const blankZone = target.closest(CHAT_CONTENT_ZONE);
  if (blankZone && keepZone.contains(blankZone)) return false;
  return true;
}

function isSamePanelInteractiveControl(active: HTMLElement, target: Element): boolean {
  if (!target.closest(KEEP_KEYBOARD_CONTROL)) return false;
  const composerZone = active.closest(CHAT_COMPOSER_ZONE);
  if (!composerZone) return false;
  const composerPanel = resolveChatPanel(composerZone);
  const targetPanel = resolveChatPanel(target);
  return Boolean(composerPanel && composerPanel === targetPanel);
}

function isSamePanelChatContent(active: HTMLElement, target: Element): boolean {
  const composerZone = active.closest(CHAT_COMPOSER_ZONE);
  if (!composerZone) return false;
  const contentZone = target.closest(CHAT_CONTENT_ZONE);
  if (!contentZone) return false;
  const composerPanel = resolveChatPanel(composerZone);
  const contentPanel = resolveChatPanel(contentZone);
  return Boolean(composerPanel && composerPanel === contentPanel);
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
 * On touch devices, tapping composer controls, adjacent option bars, popovers, or message action
 * buttons dispatches a compatibility `mousedown` that blurs the active text field. Preventing
 * default only inside those protected zones/controls keeps the IME open while allowing taps or
 * downward swipes on blank areas of the matching chat content pane to dismiss the keyboard cleanly
 * without clearing the draft or interfering with other inputs (such as sidebar rename fields).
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
    const active = doc.activeElement;
    if (!isTextInput(active)) return;
    const target = resolveElement(event.target);
    if (!target) return;
    if (target.closest(EDITABLE_OR_NATIVE)) return;
    const label = target.closest("label");
    if (label?.control && label.control !== active && isTextInput(label.control)) return;
    if (!isInKeepKeyboardZone(target) && !isSamePanelInteractiveControl(active, target)) return;
    event.preventDefault();
  };

  const onTouchStart = (event: TouchEvent) => {
    lastTouchAt = Date.now();
    touchState = null;
    if (event.touches.length !== 1) return;
    const active = doc.activeElement;
    if (!isTextInput(active)) return;
    const target = resolveElement(event.target);
    if (!target || !isSamePanelChatContent(active, target)) return;
    if (target.closest(SWIPE_IGNORE_TARGET)) return;
    if (hasActiveTranscriptSelection(doc, active)) return;
    const point = event.touches[0];
    if (!point) return;
    touchState = {
      id: point.identifier,
      startX: point.clientX,
      startY: point.clientY,
      startedAt: lastTouchAt,
      maxDist: 0,
      targetInput: active,
      allowTapDismiss: !target.closest(TAP_IGNORE_TARGET),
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
    if (hasActiveTranscriptSelection(doc, touchState.targetInput)) {
      touchState = null;
      return;
    }
    if (touchState.maxDist < TAP_MAX_MOVE_PX && Date.now() - touchState.startedAt > TAP_MAX_DURATION_MS) {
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
    if (current.dismissed || !current.allowTapDismiss) return;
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
