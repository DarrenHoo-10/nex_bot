import { useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from "react";
import { Check, ChevronRight, Search } from "lucide-react";
import { Dialog } from "../ui/Dialog";
import { PlushTabMark } from "./WorkspaceTabs";
import { str, type RecordRow } from "../api";
import { useAnchoredPopover } from "./anchored-popover";
import { AgentAvatar } from "./AgentAvatar";

const rowHeight = 44;
const copies = 9;
const panelClearance = 28; // Viewport margin, anchor gap and panel border/padding.
const wrap = (index: number, count: number) => (index % count + count) % count;

interface SwitcherProps {
  assistants: RecordRow[];
  activeId: string;
  onSelect(id: string): void;
  children: ReactNode;
  phone?: boolean;
  onAgent?(): void;
  agentWaiting?: number;
}

export function AssistantSwitcher(props: SwitcherProps) {
  return props.phone ? <PhoneSwitcher {...props}/> : <DesktopSwitcher {...props}/>;
}

function PhoneSwitcher({ assistants, activeId, onSelect, children, onAgent, agentWaiting = 0 }: SwitcherProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const current = assistants.find(item => item.id === activeId);
  const list = useRef<HTMLDivElement>(null);
  const term = query.trim().toLocaleLowerCase();
  const close = () => { setOpen(false); setQuery(""); };
  useEffect(() => {
    if (!open || !list.current) return;
    if (term) list.current.scrollTop = 0;
    else list.current.querySelector('[aria-current="true"]')?.scrollIntoView({ block: "nearest" });
  }, [open, term]);
  const results = open ? assistants.filter(bot => str(bot.name).toLocaleLowerCase().includes(term)) : [];
  return <>
    <button type="button" className="contact-heading who glass assistant-switch-trigger"
      aria-label={`${str(current?.name)}，切换助手`} aria-haspopup="dialog" aria-expanded={open}
      onClick={() => setOpen(true)}>{children}</button>
    <Dialog open={open} variant="sheet" title="切换助手" onClose={close}
      className="assistant-sheet" headerClassName="assistant-sheet-head" bodyClassName="assistant-sheet-body">
      {(assistants.length > 6 || query) && <label className="assistant-sheet-search">
        <Search size={16} aria-hidden="true"/>
        <input type="search" placeholder="搜索助手" aria-label="搜索助手" value={query} onChange={event => setQuery(event.target.value)}/>
      </label>}
      <div ref={list} className="assistant-sheet-list">
        {results.length === 0 && <p role="status">没有匹配结果</p>}
        {results.map(bot => {
          const selected = bot.id === activeId;
          const count = Number(bot.unread_count) || 0;
          return <button key={str(bot.id)} type="button" className="assistant-sheet-row" aria-current={selected || undefined}
            onClick={() => { close(); if (!selected) onSelect(str(bot.id)); }}>
            <AgentAvatar bot={bot} allBots={assistants} size={34}/>
            <span className="assistant-switch-name">{bot.name}</span>
            {selected ? <Check size={18} aria-hidden="true"/> : count > 0 && <small aria-label={`${count} 条未读`}>{count}</small>}
          </button>;
        })}
      </div>
      {onAgent && <div className="assistant-sheet-footer">
        <button type="button" className="assistant-sheet-row" onClick={() => { close(); onAgent(); }}>
          <PlushTabMark variant="agent" size={26}/><span className="assistant-switch-name">切换到 Agent</span>
          {agentWaiting > 0 && <small>{agentWaiting} 待处理</small>}<ChevronRight size={16} aria-hidden="true"/>
        </button>
      </div>}
    </Dialog>
  </>;
}

function DesktopSwitcher({ assistants, activeId, onSelect, children }: SwitcherProps) {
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
  const visibleRows = Math.min(count, availableRows);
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
