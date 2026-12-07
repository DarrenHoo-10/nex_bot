import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import {
  CalendarDays,
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
} from "lucide-react";
import { shanghaiDate, monthDays, parseDate, shiftDate } from "./calendar-model";

// Native top-layer popovers stay above dialogs without escaping their focus scope.
function Picker({
  label,
  display,
  children,
  disabled = false,
  className = "",
}: {
  label: string;
  display: ReactNode;
  children: (close: () => void) => ReactNode;
  disabled?: boolean;
  className?: string;
}) {
  const id = useId(),
    trigger = useRef<HTMLButtonElement>(null),
    panel = useRef<HTMLDivElement>(null),
    [open, setOpen] = useState(false);
  const close = () => {
    panel.current?.hidePopover();
    trigger.current?.focus();
  };
  const position = () => {
    const p = panel.current,
      b = trigger.current;
    if (!p || !b) return;
    const r = b.getBoundingClientRect();
    const width = Math.min(p.offsetWidth, window.innerWidth - 24);
    p.style.left = `${Math.max(12, Math.min(r.left, window.innerWidth - width - 12))}px`;
    p.style.top = `${Math.max(12, r.bottom + 8 + p.offsetHeight < window.innerHeight - 12 ? r.bottom + 8 : r.top - p.offsetHeight - 8)}px`;
  };
  useEffect(() => {
    if (!open) return;
    const observer = new ResizeObserver(position);
    if (panel.current) observer.observe(panel.current);
    window.addEventListener("resize", position);
    window.addEventListener("scroll", position, true);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", position);
      window.removeEventListener("scroll", position, true);
    };
  }, [open]);
  return (
    <div className={`soft-picker ${className}`}>
      <button
        type="button"
        ref={trigger}
        className="picker-trigger"
        aria-label={label}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={id}
        disabled={disabled}
        onClick={() => {
          if (open) {
            close();
            return;
          }
          panel.current?.showPopover();
          position();
          panel.current
            ?.querySelector<HTMLElement>("[data-initial-focus]")
            ?.focus();
        }}
      >
        {display}
        <ChevronDown className="picker-chevron" size={13} />
      </button>
      <div
        id={id}
        ref={panel}
        popover="auto"
        role="dialog"
        aria-label={`${label}选择`}
        className="picker-popover"
        onToggle={(e) =>
          setOpen((e as unknown as { newState: string }).newState === "open")
        }
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            close();
          }
        }}
      >
        {children(close)}
      </div>
    </div>
  );
}

export type PickOption = {
  value: string;
  label: string;
  icon?: ReactNode;
  hint?: string;
};
export function SoftSelect({
  label,
  options,
  value,
  defaultValue = "",
  onChange,
  name,
  disabled = false,
}: {
  label: string;
  options: PickOption[];
  value?: string;
  defaultValue?: string;
  onChange?: (value: string) => void;
  name?: string;
  disabled?: boolean;
}) {
  const [local, setLocal] = useState(defaultValue),
    current = value ?? local,
    selected = options.find((o) => o.value === current) || options[0];
  return (
    <>
      <input type="hidden" name={name} value={current} />
      <Picker
        label={label}
        disabled={disabled}
        display={
          <span className="picker-value">
            {selected.icon}
            <span>{selected.label}</span>
          </span>
        }
      >
        {(close) => (
          <div
            className="picker-options"
            role="listbox"
            aria-label={label}
            onKeyDown={(e) => {
              const buttons = Array.from(
                e.currentTarget.querySelectorAll<HTMLButtonElement>(
                  "[role=option]",
                ),
              );
              const index = buttons.indexOf(
                document.activeElement as HTMLButtonElement,
              );
              if (["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) {
                e.preventDefault();
                buttons[
                  e.key === "Home"
                    ? 0
                    : e.key === "End"
                      ? buttons.length - 1
                      : (index +
                          (e.key === "ArrowDown" ? 1 : -1) +
                          buttons.length) %
                        buttons.length
                ]?.focus();
              }
            }}
          >
            {options.map((option) => (
              <button
                type="button"
                role="option"
                aria-selected={option.value === current}
                data-initial-focus={option.value === current ? "" : undefined}
                className="picker-option"
                key={option.value}
                onClick={() => {
                  setLocal(option.value);
                  onChange?.(option.value);
                  close();
                }}
              >
                {option.icon}
                <span className="picker-option-copy">
                  <strong>{option.label}</strong>
                  {option.hint && <small>{option.hint}</small>}
                </span>
                {option.value === current && (
                  <Check size={14} className="picker-check" />
                )}
              </button>
            ))}
          </div>
        )}
      </Picker>
    </>
  );
}

export function DatePicker({
  label,
  value,
  defaultValue = "",
  onChange,
  name,
  clearable = true,
  compact = false,
  disabled = false,
  today = shanghaiDate(),
}: {
  label: string;
  value?: string;
  defaultValue?: string;
  onChange?: (value: string | null) => void;
  name?: string;
  clearable?: boolean;
  compact?: boolean;
  disabled?: boolean;
  today?: string;
}) {
  const [local, setLocal] = useState(defaultValue),
    current = (value ?? local) || (clearable ? "" : today),
    [month, setMonth] = useState(current || today),
    [focusDay, setFocusDay] = useState(current || today),
    grid = useRef<HTMLDivElement>(null);
  useEffect(() => {
    setMonth(current || today);
    setFocusDay(current || today);
  }, [current, today]);
  const pick = (date: string | null, close: () => void) => {
    setLocal(date ?? "");
    onChange?.(date);
    close();
  };
  const moveFocus = (date: string) => {
    setFocusDay(date);
    setMonth(date);
    requestAnimationFrame(() =>
      grid.current
        ?.querySelector<HTMLButtonElement>(`[data-date="${date}"]`)
        ?.focus(),
    );
  };
  return (
    <>
      <input type="hidden" name={name} value={current} />
      <Picker
        label={label}
        disabled={disabled}
        className={compact ? "picker-compact" : ""}
        display={
          <span className="picker-value">
            <CalendarDays size={15} />
            {!compact && (
              <span>
                {current
                  ? `${current.slice(0, 4) !== today.slice(0, 4) ? current.slice(0, 4) + "年" : ""}${Number(current.slice(5, 7))}月${Number(current.slice(8))}日`
                  : "无日期"}
              </span>
            )}
          </span>
        }
      >
        {(close) => (
          <div className="picker-calendar">
            <div className="picker-calendar-heading">
              <strong aria-live="polite">
                {parseDate(month).getFullYear()}
                <span>年</span> {parseDate(month).getMonth() + 1}
                <span>月</span>
              </strong>
              <div>
                <button
                  type="button"
                  aria-label="日历上个月"
                  onClick={() => {
                    const next = shiftDate(month, -1, "month");
                    setMonth(next);
                    setFocusDay(next);
                  }}
                >
                  <ChevronLeft size={16} />
                </button>
                <button
                  type="button"
                  aria-label="日历下个月"
                  onClick={() => {
                    const next = shiftDate(month, 1, "month");
                    setMonth(next);
                    setFocusDay(next);
                  }}
                >
                  <ChevronRight size={16} />
                </button>
              </div>
            </div>
            <div className="picker-weekdays">
              {["一", "二", "三", "四", "五", "六", "日"].map((d) => (
                <span key={d}>{d}</span>
              ))}
            </div>
            <div
              className="picker-days"
              ref={grid}
              role="group"
              aria-label="选择日期"
              onKeyDown={(e) => {
                const target = e.target as HTMLButtonElement,
                  date = target.dataset.date;
                if (!date) return;
                let next = "";
                if (e.key === "ArrowLeft") next = shiftDate(date, -1);
                if (e.key === "ArrowRight") next = shiftDate(date, 1);
                if (e.key === "ArrowUp") next = shiftDate(date, -7);
                if (e.key === "ArrowDown") next = shiftDate(date, 7);
                if (e.key === "PageUp") next = shiftDate(date, -1, "month");
                if (e.key === "PageDown") next = shiftDate(date, 1, "month");
                if (e.key === "Home")
                  next = shiftDate(date, -((parseDate(date).getDay() + 6) % 7));
                if (e.key === "End")
                  next = shiftDate(
                    date,
                    6 - ((parseDate(date).getDay() + 6) % 7),
                  );
                if (next) {
                  e.preventDefault();
                  moveFocus(next);
                }
              }}
            >
              {monthDays(month).map((date) => (
                <button
                  type="button"
                  key={date}
                  data-date={date}
                  data-initial-focus={date === focusDay ? "" : undefined}
                  tabIndex={date === focusDay ? 0 : -1}
                  aria-label={date}
                  aria-pressed={date === current}
                  aria-current={date === today ? "date" : undefined}
                  className={`${date.slice(0, 7) !== month.slice(0, 7) ? "is-outside" : ""} ${date === current ? "is-chosen" : ""} ${date === today ? "is-today" : ""}`}
                  onClick={() => pick(date, close)}
                >
                  {Number(date.slice(8))}
                </button>
              ))}
            </div>
            <div className="picker-shortcuts">
              <button type="button" onClick={() => pick(today, close)}>
                今天
              </button>
              <button
                type="button"
                onClick={() => pick(shiftDate(today, 1), close)}
              >
                明天
              </button>
              <button
                type="button"
                onClick={() => pick(shiftDate(today, 7), close)}
              >
                一周后
              </button>
              {clearable && (
                <button
                  type="button"
                  className="picker-clear"
                  onClick={() => pick(null, close)}
                >
                  无日期
                </button>
              )}
            </div>
          </div>
        )}
      </Picker>
    </>
  );
}
