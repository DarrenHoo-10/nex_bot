import { useEffect, useId, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronDown, Search, X } from "lucide-react";
import { useCompactComposer } from "../components/use-compact-composer";

export interface StatsFilterOption {
  value: string;
  label: string;
}

export interface StatsFilterSelectProps {
  title: string;
  ariaLabel: string;
  value: string;
  options: readonly StatsFilterOption[];
  icon?: ReactNode;
  onChange(value: string): void;
}

const SKIN_VARS = [
  "--na-canvas",
  "--na-paper",
  "--na-inset",
  "--na-hover",
  "--na-soft",
  "--na-ink",
  "--na-muted",
  "--na-line",
  "--na-accent",
  "--stats-caption",
] as const;

function readSkinVars(el: HTMLElement): Record<string, string> {
  const host = el.closest(".na-stats") ?? el.closest(".cli-app") ?? el;
  const computed = getComputedStyle(host);
  const vars: Record<string, string> = {};
  for (const name of SKIN_VARS) {
    const val = computed.getPropertyValue(name).trim();
    if (val) vars[name] = val;
  }
  return vars;
}

export function StatsFilterSelect({
  title,
  ariaLabel,
  value,
  options,
  icon,
  onChange,
}: StatsFilterSelectProps) {
  const compact = useCompactComposer();
  const listId = useId();
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [portalStyle, setPortalStyle] = useState<CSSProperties | null>(null);
  const [darkMode, setDarkMode] = useState("0");

  const currentOption = options.find((opt) => opt.value === value) ?? options[0];
  const active = value !== "";
  const showSearch = options.length >= 8;

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return options;
    return options.filter((opt) => opt.label.toLowerCase().includes(q) || opt.value.toLowerCase().includes(q));
  }, [options, query]);

  const openMenu = () => {
    const btn = triggerRef.current;
    if (!btn) return;
    const vars = readSkinVars(btn);
    const dark = btn.closest<HTMLElement>("[data-dark]")?.dataset.dark ?? document.documentElement.dataset.dark ?? "0";
    setDarkMode(dark);
    setQuery("");

    if (compact) {
      setPortalStyle(vars as CSSProperties);
      setOpen(true);
      return;
    }

    const rect = btn.getBoundingClientRect();
    const width = Math.min(280, Math.max(rect.width, 184), window.innerWidth - 24);
    const spaceBelow = window.innerHeight - rect.bottom - 12;
    const spaceAbove = rect.top - 12;
    const openBelow = spaceBelow >= 220 || spaceBelow >= spaceAbove;
    const maxHeight = Math.max(140, Math.min(340, openBelow ? spaceBelow : spaceAbove));
    const left = Math.max(12, Math.min(rect.left, window.innerWidth - width - 12));

    const style: Record<string, string | number> = {
      ...vars,
      width,
      maxHeight,
      left,
    };
    if (openBelow) {
      style.top = rect.bottom + 6;
    } else {
      style.bottom = window.innerHeight - rect.top + 6;
    }
    setPortalStyle(style as CSSProperties);
    setOpen(true);
  };

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (triggerRef.current?.contains(target) || menuRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    const onResize = () => {
      if (!compact) setOpen(false);
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("resize", onResize);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", onResize);
    };
  }, [open, compact]);

  const selectValue = (next: string) => {
    onChange(next);
    setOpen(false);
  };

  const listContent = (
    <>
      {showSearch ? (
        <label className="na-stats-select-search">
          <Search size={13} aria-hidden="true" />
          <input
            type="text"
            value={query}
            placeholder={`搜索${title}`}
            aria-label={`搜索${title}`}
            onChange={(event) => setQuery(event.target.value)}
          />
          {query ? (
            <button
              type="button"
              className="na-stats-select-clear"
              aria-label="清空搜索"
              onClick={() => setQuery("")}
            >
              <X size={12} />
            </button>
          ) : null}
        </label>
      ) : null}
      <div className="na-stats-select-list" id={listId} role="listbox" aria-label={ariaLabel}>
        {filtered.map((opt) => {
          const selected = opt.value === value;
          return (
            <button
              key={opt.value || "__all__"}
              type="button"
              role="option"
              data-value={opt.value}
              aria-selected={selected}
              className={`na-stats-select-option${selected ? " is-selected" : ""}`}
              onClick={() => selectValue(opt.value)}
            >
              <span className="na-stats-select-option-label">{opt.label}</span>
              {selected ? <Check size={14} className="na-stats-select-check" aria-hidden="true" /> : null}
            </button>
          );
        })}
        {!filtered.length ? <div className="na-stats-select-empty">无匹配项</div> : null}
      </div>
    </>
  );

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        className="na-stats-select-trigger"
        data-active={active}
        data-open={open}
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        onClick={() => (open ? setOpen(false) : openMenu())}
      >
        {icon ? <span className="na-stats-select-icon" aria-hidden="true">{icon}</span> : null}
        <span className="na-stats-select-value">{currentOption?.label ?? ""}</span>
        <ChevronDown size={13} className="na-stats-select-chevron" aria-hidden="true" />
      </button>

      {open && portalStyle
        ? createPortal(
            compact ? (
              <div
                className="na-stats-select-backdrop"
                data-dark={darkMode}
                style={portalStyle}
                onClick={(event) => {
                  if (event.target === event.currentTarget) setOpen(false);
                }}
              >
                <div ref={menuRef} className="na-stats-select-sheet" role="dialog" aria-modal="true" aria-label={ariaLabel}>
                  <div className="na-stats-select-sheet-head">
                    <strong>{title}</strong>
                    <button
                      type="button"
                      className="na-stats-select-close"
                      aria-label="关闭"
                      onClick={() => setOpen(false)}
                    >
                      <X size={16} />
                    </button>
                  </div>
                  {listContent}
                </div>
              </div>
            ) : (
              <div
                ref={menuRef}
                className="na-stats-select-popover"
                data-dark={darkMode}
                style={portalStyle}
              >
                {listContent}
              </div>
            ),
            document.body,
          )
        : null}
    </>
  );
}
