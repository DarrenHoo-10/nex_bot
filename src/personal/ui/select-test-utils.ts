import { act } from "react";

// happy-dom versions without the Popover API can still exercise the full selection flow.
export function setupTestPopovers() {
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
}

export async function openSelect(container: ParentNode) {
  setupTestPopovers();
  const trigger = container.querySelector<HTMLButtonElement>('[role="combobox"]')!;
  await act(async () => trigger.click());
  return document.getElementById(trigger.getAttribute("aria-controls")!)!;
}

export async function chooseOption(container: ParentNode, value: string) {
  const list = await openSelect(container);
  const option = [...list.querySelectorAll<HTMLElement>('[role="option"]')].find(item => item.dataset.value === value);
  if (!option) throw new Error(`Missing option: ${value}`);
  await act(async () => option.click());
}
