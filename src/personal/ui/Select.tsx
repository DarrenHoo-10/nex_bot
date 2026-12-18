import { forwardRef, useId, useImperativeHandle, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronDown } from "lucide-react";
import { useAnchoredPopover } from "../components/anchored-popover";
import "./select.css";

export interface SelectOption {
  value: string;
  label: string;
  disabled?: boolean;
}

export interface SelectProps {
  options: readonly SelectOption[];
  value?: string;
  defaultValue?: string;
  onChange?(value: string): void;
  name?: string;
  required?: boolean;
  disabled?: boolean;
  placeholder?: string;
  "aria-label"?: string;
  className?: string;
}

const menuSize = { minWidth: "anchor", maxHeight: 280 } as const;

export const Select = forwardRef<HTMLButtonElement, SelectProps>(function Select({
  options, value, defaultValue, onChange, name, required, disabled, placeholder, "aria-label": label, className,
}, ref) {
  const id = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  useImperativeHandle(ref, () => trigger.current!, []);

  const [localValue, setLocalValue] = useState(defaultValue);
  const [highlight, setHighlight] = useState<number | null>(null);
  const [menuHost, setMenuHost] = useState<HTMLElement | null>(null);
  const [invalid, setInvalid] = useState(false);
  const requested = value ?? localValue;
  const first = options.findIndex(option => !option.disabled);
  const match = options.findIndex(option => option.value === requested);
  // Like a single native select, an uninitialised field defaults to its first enabled option.
  const allowEmpty = placeholder !== undefined || (required && requested === "");
  const selected = match < 0 && !allowEmpty ? first : match;
  const current = options[selected];
  const missing = required && (!current?.value || current.disabled);
  const open = highlight !== null && !disabled && options.length > 0;
  const active = highlight !== null && options[highlight] && !options[highlight].disabled ? highlight : first;

  function close() {
    setHighlight(null);
  }

  function show(index = selected) {
    const button = trigger.current;
    if (!button || button.matches(":disabled")) return;
    button.focus({ preventScroll: true });
    if (!options.length) return;
    // The button is the label's native control. Keep the option text and clicks outside that label.
    setMenuHost(button.closest("label")?.parentElement ?? null);
    setHighlight(index);
  }

  function choose(index: number) {
    const option = options[index];
    if (!option || option.disabled || trigger.current?.matches(":disabled")) return;
    close();
    trigger.current?.focus({ preventScroll: true });
    if (option.value === current?.value) return;
    if (value === undefined) setLocalValue(option.value);
    onChange?.(option.value);
  }

  useAnchoredPopover(open, panel, () => trigger.current, () => [trigger.current], close, menuSize);
  useLayoutEffect(() => {
    if (!open) {
      setHighlight(null);
      return;
    }
    panel.current?.children[active]?.scrollIntoView?.({ block: "nearest" });
  }, [open, active]);

  useLayoutEffect(() => {
    const button = trigger.current;
    const form = button?.form;
    if (!missing || disabled) setInvalid(false);
    if (!button || !form) return;
    // Hidden inputs are not candidates for browser constraint validation.
    const validate = (event: Event) => {
      if (!missing || button.matches(":disabled") || event.defaultPrevented) return;
      event.preventDefault();
      event.stopPropagation();
      setInvalid(true);
      button.focus();
      show();
    };
    const reset = () => {
      setLocalValue(defaultValue);
      setInvalid(false);
      close();
    };
    form.addEventListener("submit", validate, true);
    form.addEventListener("reset", reset);
    return () => {
      form.removeEventListener("submit", validate, true);
      form.removeEventListener("reset", reset);
    };
  }, [missing, disabled, defaultValue, options.length]);

  function onKeyDown(event: KeyboardEvent<HTMLButtonElement>) {
    const { key } = event;
    if (event.nativeEvent.isComposing || event.ctrlKey || event.metaKey || event.altKey) return;
    if (key === "Tab") { close(); return; }
    if (key === "Escape" && !open) return;
    const start = open ? active : selected;
    if (key === "Escape") {
      close();
      trigger.current?.focus({ preventScroll: true });
    } else if (key === "Enter" || key === " ") {
      if (open) choose(active);
      else show();
    } else if (key === "Home" || key === "End" || key === "ArrowDown" || key === "ArrowUp") {
      const step = key === "Home" || key === "ArrowDown" ? 1 : -1;
      const edge = step === 1 ? 0 : options.length - 1;
      let next = key === "Home" || key === "End" || start < 0 ? edge : start + step;
      while (options[next]?.disabled) next += step;
      show(options[next] ? next : start);
    } else if (key.length === 1) {
      for (let offset = 1; offset <= options.length; offset++) {
        const index = (start + offset) % options.length;
        const option = options[index];
        if (!option.disabled && option.label.trimStart().toLocaleLowerCase().startsWith(key.toLocaleLowerCase())) {
          show(index);
          break;
        }
      }
    } else return;
    event.preventDefault();
    event.stopPropagation();
  }

  const list = open && <div ref={panel} id={id} className="nb-select-list" popover="manual"
    role="listbox" aria-labelledby={`${id}-trigger`} onMouseDown={event => event.preventDefault()}>
    {options.map((option, index) => <div key={option.value} id={`${id}-${index}`} role="option"
      className="nb-select-option" data-value={option.value} aria-selected={index === selected}
      aria-disabled={option.disabled || undefined} data-active={index === active || undefined}
      onPointerMove={event => {
        if (event.pointerType !== "touch" && !option.disabled && index !== active) setHighlight(index);
      }}
      onClick={() => choose(index)}>
      <span>{option.label}</span>
      {index === selected && <Check size={14} aria-hidden="true"/>}
    </div>)}
  </div>;

  return <>
    <button ref={trigger} type="button" role="combobox" id={`${id}-trigger`} disabled={disabled}
      className={className ? `nb-select-trigger ${className}` : "nb-select-trigger"}
      aria-label={label} aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined}
      aria-activedescendant={open && active >= 0 ? `${id}-${active}` : undefined}
      aria-required={required} aria-invalid={invalid || undefined} data-placeholder={!current || undefined}
      onClick={() => open ? close() : show()} onKeyDown={onKeyDown}
      onBlur={event => { if (!panel.current?.contains(event.relatedTarget)) close(); }}>
      <span>{current?.label ?? placeholder}</span>
      <ChevronDown size={14} aria-hidden="true"/>
    </button>
    {name && <input type="hidden" name={name} value={current?.value ?? ""} disabled={disabled || current?.disabled}/>}
    {list && menuHost ? createPortal(list, menuHost) : list}
  </>;
});
