import { userErrorText } from "../../lib/http-errors";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { Check, ChevronDown, Search, Square } from 'lucide-react';
import { useCompactComposer } from "./use-compact-composer";

type Catalog = { models: string[]; hasMore: boolean; names?: Record<string, string> };
export function ModelList({ models, names, value, selected, onSelect, onBulk, emptyLabel, allowCustom = false, autoFocus = false }: {
  models: string[]; value?: string; selected?: Set<string>; onSelect: (id: string) => void;
  names?: Record<string, string>;
  /** 全选 / 全不选 over the rows shown: every model, or only those matching the search. */
  onBulk?: (rows: string[], checked: boolean, filtered: boolean) => void;
  emptyLabel?: string; allowCustom?: boolean; autoFocus?: boolean;
}) {
  const [query, setQuery] = useState(''), [active, setActive] = useState(0), [top, setTop] = useState(0);
  const viewport = useRef<HTMLDivElement>(null), id = useId();
  const rows = useMemo(() => {
    const all = [...new Set([...(emptyLabel ? [''] : []), ...models])];
    const terms = query.trim().toLowerCase().split(/\s+/);
    return all.filter(model => terms.every(term => (model ? `${model} ${names?.[model] ?? ''}` : emptyLabel ?? '').toLowerCase().includes(term)));
  }, [models, names, query, emptyLabel]);
  const custom = allowCustom && query.trim().length > 0 && query.trim().length <= 200 && !rows.some(model => model === query.trim() || names?.[model] === query.trim());
  const count = rows.length + Number(custom), height = Math.min(264, Math.max(44, count * 44));
  const start = Math.max(0, Math.floor(top / 44) - 3), end = Math.min(count, start + Math.ceil(height / 44) + 7);
  const move = (next: number) => {
    next = Math.max(0, Math.min(count - 1, next)); setActive(next);
    const el = viewport.current;
    if (el && next * 44 < el.scrollTop) el.scrollTop = next * 44;
    else if (el && (next + 1) * 44 > el.scrollTop + height) el.scrollTop = (next + 1) * 44 - height;
  };
  useEffect(() => { setActive(0); setTop(0); if (viewport.current) viewport.current.scrollTop = 0; }, [query]);
  useEffect(() => { setActive(index => Math.min(index, Math.max(0, count - 1))); }, [count]);
  return <div className="model-list">
    <label className="model-search"><Search size={16}/><input autoFocus={autoFocus} role="combobox" aria-label="搜索模型" aria-expanded="true" aria-autocomplete="list" aria-controls={id} aria-activedescendant={count && active >= start && active < end ? `${id}-${active}` : undefined} placeholder="搜索模型名称…" value={query} onChange={e => setQuery(e.target.value)} onKeyDown={e => {
      if (['ArrowDown', 'ArrowUp', 'Enter'].includes(e.key)) {
        e.preventDefault(); e.stopPropagation();
        if (e.key === 'Enter' && count) onSelect(rows[active] ?? query.trim());
        else if (e.key !== 'Enter') move(active + (e.key === 'ArrowDown' ? 1 : -1));
      } else if (e.key === 'End' && e.ctrlKey) { e.preventDefault(); move(count - 1); }
      else if (e.key === 'Home' && e.ctrlKey) { e.preventDefault(); move(0); }
    }}/></label>
    <div className="model-list-count"><span>{rows.length} 个模型{selected && ` · 已选 ${selected.size}`}</span>
      {selected && onBulk && rows.length > 0 ? <span className="model-list-bulk">
        <button type="button" onMouseDown={e => e.preventDefault()} disabled={rows.every(model => selected.has(model))} onClick={() => onBulk(rows.filter(Boolean), true, !!query.trim())}>全选</button>
        <button type="button" onMouseDown={e => e.preventDefault()} disabled={!rows.some(model => selected.has(model))} onClick={() => onBulk(rows.filter(Boolean), false, !!query.trim())}>全不选</button>
      </span> : null}
    </div>
    <div ref={viewport} className="model-list-viewport" style={{ height }} onScroll={e => setTop(e.currentTarget.scrollTop)} role="listbox" id={id} aria-label="可用模型" aria-multiselectable={selected ? true : undefined}>
      <div style={{ height: count * 44, position: 'relative' }}>
        {Array.from({ length: Math.max(0, end - start) }, (_, offset) => {
          const index = start + offset, model = rows[index] ?? query.trim(), isCustom = index >= rows.length;
          const checked = selected ? selected.has(model) : model === value;
          return <div key={model} id={`${id}-${index}`} role="option" aria-selected={checked} aria-posinset={index + 1} aria-setsize={count} className="model-option" data-active={index === active} style={{ position: 'absolute', top: index * 44, height: 44 }} title={model || emptyLabel} onMouseDown={e => e.preventDefault()} onClick={() => onSelect(model)}>
            {selected && (checked ? <Check size={17}/> : <Square size={17}/>)}<span>{isCustom ? `使用「${model}」` : names?.[model] || model || emptyLabel}</span>{!selected && checked && <Check size={16}/>}
          </div>;
        })}
      </div>
      {!count && <div className="model-list-empty">没有匹配的模型</div>}
    </div>
  </div>;
}

export function ModelPicker({ value, onChange, models, names, loadModels, label = '选择模型', emptyLabel, name, disabled, open: controlledOpen, onOpenChange, anchorRef, selected, onBulk, allowCustom = true, displayValue, triggerClassName }: {
  names?: Record<string, string>;
  displayValue?: string; triggerClassName?: string;
  selected?: Set<string>; onBulk?: (rows: string[], checked: boolean, filtered: boolean) => void; allowCustom?: boolean;
  anchorRef?: RefObject<HTMLElement | null>;
  value: string; onChange: (model: string) => void; models?: string[] | null; loadModels?: () => Promise<Catalog>;
  label?: string; emptyLabel?: string; name?: string; disabled?: boolean; open?: boolean; onOpenChange?: (open: boolean) => void;
}) {
  const compact = useCompactComposer();
  const [localOpen, setLocalOpen] = useState(false), [catalog, setCatalog] = useState<Catalog>(), [loading, setLoading] = useState(false), [error, setError] = useState('');
  const open = controlledOpen ?? localOpen, setOpen = (value: boolean) => { setLocalOpen(value); onOpenChange?.(value); };
  const root = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null), loader = useRef(loadModels), generation = useRef(0);
  loader.current = loadModels;
  useEffect(() => () => { generation.current++; }, []);
  const load = async () => {
    if (!loader.current || loading) return;
    const request = ++generation.current; setLoading(true); setError('');
    try { const result = await loader.current(); if (request === generation.current) setCatalog(result); }
    catch (error) { if (request === generation.current) setError(userErrorText(error, '获取模型失败')); }
    finally { if (request === generation.current) setLoading(false); }
  };
  useEffect(() => { if (open && models == null && !catalog && !loading && !error) void load(); }, [open, models, catalog, loading, error]); // eslint-disable-line react-hooks/exhaustive-deps
  useLayoutEffect(() => {
    const el = panel.current; if (!open || !el) return;
    el.showPopover();
    const position = () => {
      const anchor = (anchorRef?.current ?? trigger.current)?.getBoundingClientRect(); if (!anchor) return;
      el.style.width = `${Math.min(Math.max(anchor.width, 340), innerWidth - 24)}px`;
      const below = innerHeight - anchor.bottom - 12, above = anchor.top - 12;
      const down = below >= Math.min(el.scrollHeight, 390) || below >= above;
      el.style.maxHeight = `${Math.max(80, down ? below : above)}px`;
      el.style.left = `${Math.max(12, Math.min(anchor.left, innerWidth - el.offsetWidth - 12))}px`;
      el.style.top = `${down ? anchor.bottom + 6 : Math.max(8, anchor.top - el.offsetHeight - 6)}px`;
    };
    const scroll = (e: Event) => { if (!el.contains(e.target as Node)) position(); };
    position(); const observer = new ResizeObserver(position); observer.observe(el);
    window.addEventListener('resize', position); document.addEventListener('scroll', scroll, true);
    const outside = (e: PointerEvent) => { if (!root.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener('pointerdown', outside);
    // Opening the list on a phone should leave text entry to an explicit search tap.
    if (compact) el.focus({ preventScroll: true });
    else el.querySelector('input')?.focus();
    return () => { observer.disconnect(); window.removeEventListener('resize', position); document.removeEventListener('scroll', scroll, true); document.removeEventListener('pointerdown', outside); if (el.isConnected) el.hidePopover(); };
  }, [open, compact]); // eslint-disable-line react-hooks/exhaustive-deps
  const options = useMemo(() => [...new Set([...(value ? [value] : []), ...(models ?? catalog?.models ?? []), ...(selected ?? [])])], [value, selected, models, catalog]);
  const labels = useMemo(() => catalog?.names ? { ...names, ...catalog.names } : names, [names, catalog]);
  const caption = displayValue || labels?.[value] || value || emptyLabel || label;
  return <div className={anchorRef ? "model-picker model-picker-menu-only" : "model-picker"} ref={root}>
    {name && <input type="hidden" name={name} value={value}/>}
    {!anchorRef && <button ref={trigger} type="button" className={triggerClassName ?? "model-picker-trigger"} title={caption} aria-label={label} aria-haspopup="dialog" aria-expanded={open} disabled={disabled} onClick={() => setOpen(!open)}><span>{caption}</span><ChevronDown size={15}/></button>}
    {open && <div ref={panel} popover="manual" className="model-picker-popover" role="dialog" aria-label={label} tabIndex={-1} onKeyDown={e => { if (e.key === 'Escape' || (!compact && e.key === 'Tab')) { if (e.key === 'Escape') e.preventDefault(); e.stopPropagation(); setOpen(false); (anchorRef?.current ?? trigger.current)?.focus(); } }}>
      <ModelList models={options} names={labels} value={value} selected={selected} onBulk={disabled ? undefined : onBulk} emptyLabel={emptyLabel} allowCustom={allowCustom} onSelect={model => { if (disabled) return; onChange(model); if (!selected) { setOpen(false); (anchorRef?.current ?? trigger.current)?.focus(); } }}/>
      {loading && <div className="model-picker-status" role="status">正在获取模型…</div>}
      {error && <div className="model-picker-status" role="alert">{error}</div>}
      {models == null && catalog?.hasMore && <div className="model-picker-status">服务仍有未返回的模型，可输入完整 ID。</div>}
      {loadModels && models == null && <button className="model-refresh" type="button" disabled={loading} onClick={() => void load()}>{error ? '重试' : '刷新列表'}</button>}
      {selected && <button type="button" className="model-refresh" onClick={() => { setOpen(false); trigger.current?.focus(); }}>完成</button>}
    </div>}
  </div>;
}

export function ModelSelection({ models, selected, onSelect, onBulk, label, disabled, allowCustom = false }: {
  models: string[]; selected: Set<string>; onSelect: (id: string) => void; onBulk?: (rows: string[], checked: boolean, filtered: boolean) => void; label: string; disabled?: boolean; allowCustom?: boolean;
}) {
  return <div className="model-selection">
    <ModelPicker value="" models={models} selected={selected} onBulk={onBulk} onChange={onSelect} label={label} disabled={disabled} allowCustom={allowCustom}/>
    <div className="model-selection-values" aria-label="已选模型">
      {selected.size ? [...selected].map(model => <span key={model} className="model-selection-value">{model}</span>) : <span className="preferences-status">未选择</span>}
    </div>
  </div>;
}
