import { useId, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from "react";
import { Search, X } from "lucide-react";
import { str, type RecordRow } from "../api";
import { useAnchoredPopover } from "./anchored-popover";
import { AgentAvatar } from "./AgentAvatar";

const rowHeight = 44;
const copies = 9;
const maxVisibleRows = 8;
const panelClearance = 28; // Viewport margin, anchor gap and panel border/padding.
const searchClearance = 44; // Compact search box height + gap when many assistants are listed.
const wrap = (index: number, count: number) => (index % count + count) % count;

export function AssistantSwitcher({ assistants, activeId, onSelect, children }: {
  assistants: RecordRow[];
  activeId: string;
  onSelect(id: string): void;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const [center, setCenter] = useState(0);
  const [query, setQuery] = useState("");
  const [availableRows, setAvailableRows] = useState(1);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const settleTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const id = useId();
  const count = assistants.length;
  const searchable = count > maxVisibleRows;
  const loop = count > 1 && !searchable;
  const filtered = useMemo(() => {
    if (!searchable) return assistants;
    const term = query.trim().toLowerCase();
    if (!term) return assistants;
    return assistants.filter((item) => str(item.name).toLowerCase().includes(term));
  }, [assistants, query, searchable]);
  const displayCount = searchable ? filtered.length : count;
  const visibleRows = Math.min(Math.max(1, displayCount), maxVisibleRows, availableRows);
  const leadingRows = Math.floor((visibleRows - 1) / 2);
  const middle = loop ? Math.floor(copies / 2) * count : 0;
  const rows = useMemo(
    () => searchable ? filtered : Array.from({ length: loop ? copies * count : count }, (_, index) => assistants[index % count]),
    [assistants, count, filtered, loop, searchable],
  );
  const activeIndex = Math.max(0, assistants.findIndex((item) => item.id === activeId));
  const firstRow = middle + activeIndex;
  const highlighted = searchable ? Math.min(center, Math.max(0, rows.length - 1)) : center;

  const close = (restoreFocus = false) => {
    setOpen(false);
    setQuery("");
    if (restoreFocus) trigger.current?.focus();
  };
  useAnchoredPopover(open, panel, () => trigger.current, () => [trigger.current], () => close(), "content");
  useLayoutEffect(() => {
    if (!open) return;
    const measure = () => {
      const anchor = trigger.current?.getBoundingClientRect();
      if (!anchor) return;
      const space = Math.max(anchor.top, window.innerHeight - anchor.bottom);
      const clearance = panelClearance + (searchable ? searchClearance : 0);
      setAvailableRows(Math.max(1, Math.floor((space - clearance) / rowHeight)));
    };
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [open, searchable]);
  useLayoutEffect(() => {
    if (!open || !list.current) return;
    if (searchable) {
      const anchor = trigger.current?.getBoundingClientRect();
      const space = anchor ? Math.max(anchor.top, window.innerHeight - anchor.bottom) : window.innerHeight;
      const rowsVisible = Math.min(count, maxVisibleRows, Math.max(1, Math.floor((space - panelClearance - searchClearance) / rowHeight)));
      list.current.scrollTop = Math.max(0, activeIndex * rowHeight - Math.floor((rowsVisible - 1) / 2) * rowHeight);
      setCenter(activeIndex);
      searchInput.current?.focus({ preventScroll: true });
      return;
    }
    list.current.scrollTop = firstRow * rowHeight;
    setCenter(firstRow);
    list.current.focus({ preventScroll: true });
    return () => clearTimeout(settleTimer.current);
  }, [open, activeIndex, count, firstRow, searchable]);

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
  const scrollRowIntoView = (index: number) => {
    const container = list.current;
    if (!container) return;
    const top = index * rowHeight;
    const bottom = top + rowHeight;
    if (top < container.scrollTop) container.scrollTop = top;
    else if (bottom > container.scrollTop + container.clientHeight) {
      container.scrollTop = Math.max(0, bottom - container.clientHeight);
    }
  };
  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      if (searchable && query) { setQuery(""); setCenter(0); return; }
      close(true);
      return;
    }
    if (searchable) {
      if (event.key === "Enter") { event.preventDefault(); choose(highlighted); return; }
      if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
      if (!rows.length) return;
      event.preventDefault();
      const next = wrap(highlighted + (event.key === "ArrowUp" ? -1 : 1), rows.length);
      setCenter(next);
      scrollRowIntoView(next);
      return;
    }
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
    {open && <div className="assistant-switch-panel" data-searchable={searchable || undefined} popover="manual" ref={panel}>
      {searchable && <label className="assistant-switch-search">
        <Search size={14} aria-hidden="true"/>
        <input ref={searchInput} type="text" value={query} placeholder="搜索助手" aria-label="搜索助手"
          onChange={(event) => { setQuery(event.target.value); setCenter(0); if (list.current) list.current.scrollTop = 0; }}
          onKeyDown={onKeyDown}/>
        {query && <button type="button" className="assistant-switch-clear" aria-label="清空搜索"
          onClick={() => { setQuery(""); setCenter(0); searchInput.current?.focus(); }}>
          <X size={13} aria-hidden="true"/>
        </button>}
      </label>}
      <div id={id} ref={list} className="assistant-switch-list" data-loop={loop} data-searchable={searchable || undefined}
        role="listbox" aria-label="切换助手" tabIndex={searchable ? -1 : 0}
        aria-activedescendant={rows.length ? `${id}-${highlighted}` : undefined} onScroll={onScroll} onKeyDown={onKeyDown}
        style={{
          "--assistant-row": `${rowHeight}px`,
          "--assistant-visible-rows": visibleRows,
          "--assistant-leading-rows": leadingRows,
          "--assistant-trailing-rows": visibleRows - leadingRows - 1,
        } as CSSProperties}>
        {rows.length === 0 ? <div className="assistant-switch-empty">未找到助手</div> : rows.map((assistant, index) => {
          const distance = index - highlighted;
          const accessible = searchable || (distance >= -Math.floor((count - 1) / 2) && distance <= Math.floor(count / 2));
          return <div key={searchable ? str(assistant.id) : index} id={`${id}-${index}`} className="assistant-switch-option" role="option"
            data-centered={index === highlighted || undefined} aria-hidden={!accessible || undefined} aria-selected={assistant.id === activeId}
            onMouseEnter={searchable ? () => setCenter(index) : undefined}
            onClick={() => choose(index)}>
            <AgentAvatar bot={assistant} allBots={assistants} size={30}/>
            <span className="assistant-switch-name">{assistant.name}</span>
          </div>;
        })}
      </div>
    </div>}
  </>;
}
