import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from "react";
import { Check, Power, Search } from "lucide-react";
import { str, type RecordRow } from "../api";
import { shouldPreserveKeyboard } from "../ui/keep-keyboard";
import { useAnchoredPopover } from "./anchored-popover";
import { AgentAvatar } from "./AgentAvatar";

const rowHeight = 44;
const copies = 9;
const maxVisibleRows = 8;
const panelClearance = 28; // Viewport margin, anchor gap and panel border/padding.
// Show six rows, or a search field and five full rows, before scrolling.
const phoneMenuSize = { maxHeight: 292, followVisualViewport: true } as const;
const wrap = (index: number, count: number) => (index % count + count) % count;

interface SwitcherHeaderAction {
  label: string;
  status: string;
  busy?: boolean;
  online?: boolean;
  onClick(): void;
}

interface SwitcherProps {
  assistants: RecordRow[];
  activeId: string;
  onSelect(id: string): void;
  headerAction?: SwitcherHeaderAction;
  children: ReactNode;
  phone?: boolean;
}

export function AssistantSwitcher(props: SwitcherProps) {
  return props.phone ? <PhoneSwitcher {...props}/> : <DesktopSwitcher {...props}/>;
}

function PhoneSwitcher({ assistants, activeId, onSelect, headerAction, children }: SwitcherProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const id = useId();
  const openedByKeyboard = useRef(false);
  const current = assistants.find(item => item.id === activeId);
  const term = query.trim().toLocaleLowerCase();
  const searchable = assistants.length > 6 || query.length > 0;

  const close = useCallback((restoreFocus = false) => {
    setOpen(false);
    setQuery("");
    if (restoreFocus && !shouldPreserveKeyboard()) trigger.current?.focus({ preventScroll: true });
  }, []);
  useAnchoredPopover(open, panel, () => trigger.current, () => [trigger.current], () => close(), phoneMenuSize, "center");

  useEffect(() => {
    if (!open) return;
    const onEscape = (event: globalThis.KeyboardEvent) => {
      if (event.isComposing || event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      close(true);
    };
    document.addEventListener("keydown", onEscape, true);
    return () => document.removeEventListener("keydown", onEscape, true);
  }, [open, close]);

  useEffect(() => {
    if (!open || !list.current) return;
    const selected = list.current.querySelector<HTMLButtonElement>('[aria-current="true"]');
    if (openedByKeyboard.current) {
      (selected ?? list.current.querySelector("button"))?.focus({ preventScroll: true });
      openedByKeyboard.current = false;
    }
    if (term) list.current.scrollTop = 0;
    else selected?.scrollIntoView?.({ block: "nearest" });
  }, [open, term]);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.nativeEvent.isComposing) return;
    const items = Array.from(list.current?.querySelectorAll<HTMLButtonElement>(".assistant-switch-row") ?? []);
    if (!items.length) return;
    if (event.target instanceof HTMLInputElement) {
      if (event.key === "ArrowDown") { event.preventDefault(); items[0].focus(); }
      return;
    }
    const index = items.indexOf(event.target as HTMLButtonElement);
    if (event.key === "ArrowDown") { event.preventDefault(); items[(index + 1) % items.length].focus(); }
    else if (event.key === "ArrowUp") { event.preventDefault(); items[index < 0 ? items.length - 1 : (index - 1 + items.length) % items.length].focus(); }
    else if (event.key === "Home") { event.preventDefault(); items[0].focus(); }
    else if (event.key === "End") { event.preventDefault(); items[items.length - 1].focus(); }
  };

  const results = open ? assistants.filter(bot => str(bot.name).toLocaleLowerCase().includes(term)) : [];
  return <>
    <button type="button" ref={trigger} className="contact-heading who glass assistant-switch-trigger"
      aria-label={`${str(current?.name)}，切换助手`} aria-haspopup="menu" aria-expanded={open} aria-controls={open ? id : undefined}
      onClick={event => {
        if (open) return close();
        openedByKeyboard.current = event.detail === 0;
        setOpen(true);
      }}>{children}</button>
    {open && <div ref={panel} id={id} className="assistant-switch-panel assistant-switch-phone"
      data-searchable={searchable || undefined} popover="manual" role="menu" aria-label="切换助手" onKeyDown={onKeyDown}>
      {headerAction && <button type="button" className="assistant-switch-action" role="menuitem" disabled={headerAction.busy}
        onClick={() => { close(); headerAction.onClick(); }}>
        <Power size={15} aria-hidden="true"/>
        <span className="assistant-switch-action-label">{headerAction.label}</span>
        <small className={`assistant-switch-action-status ${headerAction.online ? "is-online" : ""}`}>{headerAction.status}</small>
      </button>}
      {searchable && <label className="assistant-switch-search">
        <Search size={15} aria-hidden="true"/>
        <input type="search" placeholder="搜索助手" aria-label="搜索助手" value={query} onChange={event => setQuery(event.target.value)}/>
      </label>}
      <div ref={list} className="assistant-switch-phone-list">
        {results.length === 0 && <p className="assistant-switch-empty" role="status">没有匹配结果</p>}
        {results.map(bot => {
          const selected = bot.id === activeId;
          const count = Number(bot.unread_count) || 0;
          return <button key={str(bot.id)} type="button" className="assistant-switch-row" role="menuitemradio"
            aria-checked={selected} aria-current={selected || undefined}
            onClick={() => { close(); if (!selected) onSelect(str(bot.id)); }}>
            <AgentAvatar bot={bot} allBots={assistants} size={28}/>
            <span className="assistant-switch-name">{bot.name}</span>
            {selected
              ? <Check className="assistant-switch-check" size={16} aria-hidden="true"/>
              : count > 0 && <small className="assistant-switch-unread" aria-label={`${count} 条未读`}>{count}</small>}
          </button>;
        })}
      </div>
    </div>}
  </>;
}

function DesktopSwitcher({ assistants, activeId, onSelect, headerAction, children }: SwitcherProps) {
  const [open, setOpen] = useState(false);
  const [center, setCenter] = useState(0);
  const [availableRows, setAvailableRows] = useState(1);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const settleTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const id = useId();
  const count = assistants.length;
  const loop = count > 1;
  const visibleRows = Math.min(count, maxVisibleRows, availableRows);
  const leadingRows = Math.floor((visibleRows - 1) / 2);
  const middle = loop ? Math.floor(copies / 2) * count : 0;
  const rows = Array.from({ length: loop ? copies * count : count }, (_, index) => assistants[index % count]);
  const activeIndex = Math.max(0, assistants.findIndex((item) => item.id === activeId));
  const firstRow = middle + activeIndex;

  const close = (restoreFocus = false) => {
    setOpen(false);
    if (restoreFocus) trigger.current?.focus();
  };
  useAnchoredPopover(open, panel, () => trigger.current, () => [trigger.current], () => close(), "content");
  useLayoutEffect(() => {
    if (!open) return;
    const measure = () => {
      const anchor = trigger.current?.getBoundingClientRect();
      if (!anchor) return;
      const space = Math.max(anchor.top, window.innerHeight - anchor.bottom);
      setAvailableRows(Math.max(1, Math.floor((space - panelClearance) / rowHeight)));
    };
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [open]);
  useLayoutEffect(() => {
    if (!open || !list.current) return;
    list.current.scrollTop = firstRow * rowHeight;
    setCenter(firstRow);
    list.current.focus({ preventScroll: true });
    return () => clearTimeout(settleTimer.current);
  }, [open, firstRow]);

  const choose = (index: number) => {
    const assistant = rows[index];
    if (!assistant) return;
    close(true);
    if (assistant.id !== activeId) onSelect(str(assistant.id));
  };
  const onScroll = () => {
    const wheel = list.current;
    if (!wheel || !loop) return;
    const index = Math.round(wheel.scrollTop / rowHeight);
    setCenter(index);
    clearTimeout(settleTimer.current);
    settleTimer.current = setTimeout(() => {
      if (index >= count && index < rows.length - count) return;
      const equivalent = middle + wrap(index, count);
      wheel.scrollTop = equivalent * rowHeight;
      setCenter(equivalent);
    }, 180);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") { event.stopPropagation(); close(true); return; }
    if (event.key === "Enter" || event.key === " ") { event.preventDefault(); choose(center); return; }
    if (!loop || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
    event.preventDefault();
    const candidate = center + (event.key === "ArrowUp" ? -1 : 1);
    const next = candidate < 0 || candidate >= rows.length ? middle + wrap(candidate, count) : candidate;
    if (list.current) list.current.scrollTop = next * rowHeight;
    setCenter(next);
  };

  return <>
    <button type="button" ref={trigger} className="contact-heading who glass assistant-switch-trigger"
      aria-label={`${str(assistants[activeIndex]?.name)}，切换助手`} aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined}
      onClick={() => open ? close() : setOpen(true)}>
      {children}
    </button>
    {open && <div className="assistant-switch-panel" popover="manual" ref={panel}>
      {headerAction && <button type="button" className="assistant-switch-action" disabled={headerAction.busy}
        onClick={() => { close(true); headerAction.onClick(); }}>
        <Power size={15} aria-hidden="true"/>
        <span className="assistant-switch-action-label">{headerAction.label}</span>
        <small className={`assistant-switch-action-status ${headerAction.online ? "is-online" : ""}`}>{headerAction.status}</small>
      </button>}
      <div id={id} ref={list} className="assistant-switch-list" data-loop={loop} role="listbox" aria-label="切换助手" tabIndex={0}
        aria-activedescendant={`${id}-${center}`} onScroll={onScroll} onKeyDown={onKeyDown}
        style={{
          "--assistant-row": `${rowHeight}px`,
          "--assistant-visible-rows": visibleRows,
          "--assistant-leading-rows": leadingRows,
          "--assistant-trailing-rows": visibleRows - leadingRows - 1,
        } as CSSProperties}>
        {rows.map((assistant, index) => {
          const distance = index - center;
          const accessible = distance >= -Math.floor((count - 1) / 2) && distance <= Math.floor(count / 2);
          return <div key={index} id={`${id}-${index}`} className="assistant-switch-option" role="option"
            data-centered={index === center || undefined} aria-hidden={!accessible || undefined} aria-selected={assistant.id === activeId}
            onClick={() => choose(index)}>
            <AgentAvatar bot={assistant} allBots={assistants} size={30}/>
            <span className="assistant-switch-name">{assistant.name}</span>
          </div>;
        })}
      </div>
    </div>}
  </>;
}
