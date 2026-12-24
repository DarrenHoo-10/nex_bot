// Android's back gesture reaches the page as a `nex-android-back` event. Whatever sits on top of the page closes first,
// one layer per gesture; only then does a page go up a level.

import { isExposed, onScreen } from "./ui/overlay";

const ESCAPE_CLOSES = '.me-sheet[role="dialog"], .cli-supervision-panel';

function closePopover(root: ParentNode): boolean {
  // Select handles Escape on its trigger. Sending it to the list would also dismiss the enclosing editor.
  const trigger = root.querySelector<HTMLElement>('.nb-select-trigger[aria-expanded="true"]');
  if (trigger && onScreen(trigger)) { escape(trigger); return true; }
  if (!window.CSS?.supports("selector(:popover-open)")) return false;
  const popover = root.querySelector<HTMLElement>(":popover-open");
  if (!popover) return false;
  escape(popover);
  return true;
}

function closeMenu(root: ParentNode): boolean {
  const menu = [...root.querySelectorAll<HTMLElement>('[role="menu"]')].find(onScreen);
  if (!menu) return false;
  escape(menu);
  return true;
}

/** Previews and browser top-layer dialogs can cover the peek. Pane requests sit underneath it. */
export function closeAbovePeek(): boolean {
  const modal = document.querySelector<HTMLDialogElement>("dialog[open]");
  if (closePopover(modal ?? document)) return true;
  if (modal) { modal.dispatchEvent(new Event("cancel", { cancelable: true })); return true; }
  const lightbox = document.querySelector<HTMLButtonElement>('.image-lightbox button[aria-label="关闭图片预览"]');
  if (lightbox && isExposed(lightbox)) { lightbox.click(); return true; }
  const preview = document.querySelector<HTMLButtonElement>('.html-preview-dialog [aria-label="关闭全屏预览"]');
  if (preview && isExposed(preview)) { preview.click(); return true; }
  // A custom dialog may sit on either side of the peek in the stacking order.
  const account = document.querySelector<HTMLElement>(".na-acc-backdrop");
  if (account && isExposed(account)) { account.click(); return true; }
  for (const sheet of document.querySelectorAll<HTMLElement>(':is(.modal-backdrop, .dd-modal-backdrop) :is([role="dialog"], [role="alertdialog"])')) {
    if (!isExposed(sheet)) continue;
    const close = sheet.querySelector<HTMLButtonElement>('button[aria-label^="关闭"]');
    if (close) close.click();
    else escape(sheet);
    return true;
  }
  return false;
}

const steps = new Set<() => boolean>();

/**
 * Adds a step for something open inside a page (a panel, a sub-page) that closes before the page itself moves; true when it
 * did. An own `nex-android-back` listener cannot do this: browsers run every listener on `window` in the order it was added,
 * whatever its phase, so the page's handler answers as well and one gesture goes back twice.
 */
export function addBackStep(step: () => boolean): () => void {
  steps.add(step);
  return () => { steps.delete(step); };
}

/** Closes the top layer and says whether there was one. */
export function closeTopLayer(): boolean {
  if (closeAbovePeek()) return true;
  for (const selector of ['.na-request-detail-overlay button[aria-label="关闭详情"]', '.na-request-modal-overlay button[aria-label="收起"]']) {
    const button = [...document.querySelectorAll<HTMLButtonElement>(selector)].find(isExposed);
    if (button) { button.click(); return true; }
  }
  if (closeMenu(document)) return true;
  const layer = document.querySelector<HTMLElement>(ESCAPE_CLOSES);
  if (layer) { escape(layer); return true; }
  for (const step of [...steps].reverse()) if (step()) return true;
  return false;
}

/** An Escape press on `target`: it reaches the element's own handler and then the document's. */
function escape(target: HTMLElement) {
  target.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
}

/** A view's own back step, set while it is shown: true when it closed something of its own (a search, an archive view). */
export type BackStep = { current: (() => boolean) | null };
