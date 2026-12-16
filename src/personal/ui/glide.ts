// One highlight glides between the rows of the composer menus (docs/plans/2026-12-16-tone-ui-redesign.md
// §9.5) instead of each row flashing its own background. Menus get it by class, with no wiring
// per menu: the highlight is the menu's ::before, placed through `--glide-*` and shown by
// `data-glide` (styles in ../composer.css), so nothing is added to markup React owns.
// The mouse moves it, and so does keyboard focus.
const MENUS = ".composer-popover, .model-menu, .na-compose-pop, .at-menu";
const ROWS = [
  ".model-menu-row", "[data-skill-result]", "[role='menuitem']", "[role='menuitemradio']",
  ".na-add-menu > button", ".na-permission-menu > button", ".at-menu > button",
].join(", ");

export function installMenuGlide(doc: Document = document): () => void {
  let menu: HTMLElement | null = null, row: Element | null = null;
  const hide = () => {
    menu?.removeAttribute("data-glide");
    menu = null;
    row = null;
  };
  const place = (target: Element, host: HTMLElement) => {
    if (target === row && host === menu && host.hasAttribute("data-glide")) return;
    // A first appearance shows in place; moves between rows of the same menu glide.
    const fresh = host !== menu || !host.hasAttribute("data-glide");
    if (menu && menu !== host) menu.removeAttribute("data-glide");
    menu = host;
    row = target;
    const box = host.getBoundingClientRect(), rect = target.getBoundingClientRect();
    host.style.setProperty("--glide-x", `${rect.left - box.left - host.clientLeft + host.scrollLeft}px`);
    host.style.setProperty("--glide-y", `${rect.top - box.top - host.clientTop + host.scrollTop}px`);
    host.style.setProperty("--glide-w", `${rect.width}px`);
    host.style.setProperty("--glide-h", `${rect.height}px`);
    host.setAttribute("data-glide", fresh ? "fresh" : "on");
    if (fresh) requestAnimationFrame(() => { if (menu === host && host.getAttribute("data-glide") === "fresh") host.setAttribute("data-glide", "on"); });
  };
  const rowOf = (target: EventTarget | null) => {
    const found = target instanceof Element ? target.closest(ROWS) : null;
    const host = found?.closest<HTMLElement>(MENUS);
    return found && host && !found.matches(":disabled") ? { found, host } : null;
  };
  const over = (event: PointerEvent) => {
    if (event.pointerType !== "mouse") return;
    const hit = rowOf(event.target);
    if (hit) place(hit.found, hit.host);
    else if (menu && !(event.target instanceof Node && menu.contains(event.target))) hide();
  };
  const focus = (event: FocusEvent) => {
    const hit = rowOf(event.target);
    if (hit && hit.found.matches(":focus-visible")) place(hit.found, hit.host);
  };
  // A list scrolling under the highlight would leave it on the wrong row.
  const scroll = (event: Event) => { if (menu && event.target instanceof Node && menu.contains(event.target)) hide(); };
  doc.addEventListener("pointerover", over);
  doc.addEventListener("focusin", focus);
  doc.addEventListener("scroll", scroll, true);
  return () => {
    hide();
    doc.removeEventListener("pointerover", over);
    doc.removeEventListener("focusin", focus);
    doc.removeEventListener("scroll", scroll, true);
  };
}
