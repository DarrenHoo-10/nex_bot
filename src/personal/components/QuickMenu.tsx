// Phone: one "+" under the right thumb. A tap opens the menu, or goes straight to the action you chose for it;
// a long press always opens the menu, and sliding onto a row before letting go picks it.
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { Cable, Check, ChevronLeft, ChevronRight, ListTodo, Plus, Search, SquareTerminal, UserRoundPlus, UsersRound } from "lucide-react";
import { addBackStep } from "../android-back";
import { prefersReducedMotion } from "../ui/motion";

export type QuickAction = "session" | "assistant" | "group" | "external" | "todo" | "search";
type TapChoice = "menu" | QuickAction;
const KEY = "nexbot.quick-action", HOLD_MS = 320, SETTLE = "cubic-bezier(.32, .72, 0, 1)";
const ACTIONS: Record<QuickAction, { label: string; icon: ReactNode }> = {
  session: { label: "新建 Agent 会话", icon: <SquareTerminal size={19}/> },
  assistant: { label: "新建助手", icon: <UserRoundPlus size={19}/> },
  group: { label: "新建群组", icon: <UsersRound size={19}/> },
  external: { label: "接入外部 Bot", icon: <Cable size={19}/> },
  todo: { label: "记待办", icon: <ListTodo size={19}/> },
  search: { label: "搜索", icon: <Search size={19}/> },
};
const isAction = (value: string | null): value is QuickAction => value !== null && Object.hasOwn(ACTIONS, value);
function savedChoice(): TapChoice {
  try { const value = localStorage.getItem(KEY); return isAction(value) ? value : "menu"; } catch { return "menu"; }
}

/** `actions` lists what this page offers, most likely first. */
export function QuickMenu({ actions, onAction }: { actions: readonly QuickAction[]; onAction(action: QuickAction): void }) {
  const [view, setView] = useState<"closed" | "actions" | "choice">("closed");
  const [choice, setChoice] = useState<TapChoice>(savedChoice);
  const button = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  const hold = useRef<{ timer: number; id: number; opened: boolean } | null>(null);
  const ghostCleanup = useRef<{ node: HTMLElement; timer: number } | null>(null);
  const hot = useRef<HTMLElement | null>(null);
  const open = view !== "closed";

  const clearGhost = useCallback(() => {
    const g = ghostCleanup.current;
    if (!g) return;
    ghostCleanup.current = null;
    window.clearTimeout(g.timer);
    g.node.remove();
  }, []);

  const close = useCallback((refocus = false) => {
    clearGhost();
    const node = panel.current;
    if (node && !prefersReducedMotion() && typeof node.animate === "function") {
      const ghost = node.cloneNode(true) as HTMLElement;
      ghost.inert = true;
      ghost.setAttribute("aria-hidden", "true");
      node.parentElement?.append(ghost);
      const anim = ghost.animate([{ clipPath: "inset(0 0 0 0 round 24px)", opacity: 1 }, { clipPath: "inset(calc(100% - 54px) 0 0 calc(100% - 54px) round 27px)", opacity: 0 }], { duration: 240, easing: SETTLE, fill: "forwards" });
      const timer = window.setTimeout(clearGhost, 260);
      ghostCleanup.current = { node: ghost, timer };
      anim.finished.then(clearGhost, clearGhost);
    }
    setView("closed");
    if (refocus) button.current?.focus({ preventScroll: true });
  }, [clearGhost]);
  useEffect(() => () => {
    clearGhost();
    if (hold.current) { window.clearTimeout(hold.current.timer); hold.current = null; }
  }, [clearGhost]);
  const run = (action: QuickAction) => { close(); onAction(action); };

  useLayoutEffect(() => {
    if (open) clearGhost();
    const node = panel.current;
    if (!open || !node || prefersReducedMotion() || typeof node.animate !== "function") return;
    node.animate([{ clipPath: "inset(calc(100% - 54px) 0 0 calc(100% - 54px) round 27px)" }, { clipPath: "inset(0 0 0 0 round 24px)" }], { duration: 340, easing: SETTLE });
    for (const row of node.querySelectorAll<HTMLElement>("[role^=menuitem]")) row.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 200, delay: 70, easing: "linear", fill: "backwards" });
  }, [open, clearGhost]);
  useEffect(() => {
    if (!open) return;
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.preventDefault(); close(true); return; }
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      event.preventDefault();
      const rows = [...panel.current?.querySelectorAll<HTMLElement>("[role^=menuitem]") ?? []], at = rows.indexOf(document.activeElement as HTMLElement);
      rows[(at + (event.key === "ArrowDown" ? 1 : rows.length - 1) + (at < 0 && event.key === "ArrowUp" ? 1 : 0)) % rows.length]?.focus();
    };
    document.addEventListener("keydown", key);
    const back = addBackStep(() => { close(); return true; });
    return () => { document.removeEventListener("keydown", key); back(); };
  }, [open, close]);

  const point = (x: number, y: number) => {
    const row = document.elementFromPoint(x, y)?.closest<HTMLElement>(".quick-menu [role^=menuitem]") ?? null;
    if (row === hot.current) return;
    hot.current?.removeAttribute("data-hot");
    hot.current = row;
    row?.setAttribute("data-hot", "");
  };
  const onPointerDown = (event: ReactPointerEvent<HTMLButtonElement>) => {
    if (open || (event.pointerType === "mouse" && event.button !== 0)) return;
    const state = { id: event.pointerId, opened: false, timer: window.setTimeout(() => { state.opened = true; setView("actions"); navigator.vibrate?.(8); }, HOLD_MS) };
    hold.current = state;
    try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* released already */ }
  };
  const onPointerMove = (event: ReactPointerEvent<HTMLButtonElement>) => { if (hold.current?.opened && hold.current.id === event.pointerId) point(event.clientX, event.clientY); };
  const onPointerEnd = (event: ReactPointerEvent<HTMLButtonElement>) => {
    const state = hold.current;
    if (!state || state.id !== event.pointerId) return;
    window.clearTimeout(state.timer);
    const row = hot.current;
    hot.current = null;
    row?.removeAttribute("data-hot");
    // The click that follows a long press must not toggle the menu it opened.
    if (state.opened) { row?.click(); window.setTimeout(() => { hold.current = null; }); }
    else hold.current = null;
  };
  const choose = (next: TapChoice) => {
    setChoice(next);
    try { if (next === "menu") localStorage.removeItem(KEY); else localStorage.setItem(KEY, next); } catch { /* lasts for the page */ }
    setView("actions");
  };
  const direct = choice !== "menu" && actions.includes(choice) ? choice : undefined;

  return <div className="quick-menu">
    {open ? <div className="quick-menu-away" aria-hidden="true" onPointerDown={event => { event.preventDefault(); close(); }}/> : null}
    <button ref={button} type="button" className="phone-create" aria-haspopup="menu" aria-expanded={open}
      aria-label={direct ? `${ACTIONS[direct].label}，长按打开更多` : "新建与快捷操作"}
      onContextMenu={event => event.preventDefault()}
      onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={onPointerEnd} onPointerCancel={onPointerEnd}
      onClick={() => { if (hold.current?.opened) return; if (direct) onAction(direct); else setView("actions"); }}><Plus size={22} strokeWidth={2.2} aria-hidden="true"/></button>
    {open ? <div ref={panel} className="quick-menu-panel" role="menu" aria-label={view === "choice" ? "轻点时" : "快捷操作"}>
      {view === "actions" ? <>
        {actions.map(action => <button key={action} type="button" role="menuitem" onClick={() => run(action)}>{ACTIONS[action].icon}<span>{ACTIONS[action].label}</span></button>)}
        <i role="separator"/>
        <button type="button" role="menuitem" className="is-quiet" onClick={() => setView("choice")}><span>轻点时</span><small>{direct ? ACTIONS[direct].label : "打开菜单"}</small><ChevronRight size={15}/></button>
      </> : <>
        <button type="button" role="menuitem" className="is-quiet is-head" onClick={() => setView("actions")}><ChevronLeft size={16}/><span>轻点时</span></button>
        {(["menu", ...actions] as const).map(item => <button key={item} type="button" role="menuitemradio" aria-checked={(direct ?? "menu") === item} onClick={() => choose(item)}>
          <span>{item === "menu" ? "打开菜单" : ACTIONS[item].label}</span>{(direct ?? "menu") === item ? <Check size={17} strokeWidth={2.4}/> : null}</button>)}
      </>}
    </div> : null}
  </div>;
}
