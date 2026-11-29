import { useEffect, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { Check, Palette } from "lucide-react";
import { NEXAGENT_SKINS, type NexAgentSkinId } from "./skins";

export interface SkinPickerProps {
  skin: NexAgentSkinId;
  onChange(skin: NexAgentSkinId): void;
  companionsEnabled?: boolean;
  onCompanionsChange?(enabled: boolean): void;
}

const POPOVER_VARS = ["--na-paper", "--na-ink", "--na-line", "--na-hover", "--na-soft", "--na-accent"] as const;

export function SkinPicker({ skin, onChange, companionsEnabled, onCompanionsChange }: SkinPickerProps) {
  const [open, setOpen] = useState(false);
  const [popoverStyle, setPopoverStyle] = useState<CSSProperties | null>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  const openMenu = () => {
    const button = buttonRef.current;
    if (!button) return;
    const rect = button.getBoundingClientRect();
    const style: Record<string, string | number> = {
      left: Math.max(8, Math.min(rect.right - 196, window.innerWidth - 204)),
      top: Math.max(8, Math.min(rect.bottom + 6, window.innerHeight - 236)),
    };
    const host = button.closest(".cli-app");
    if (host) {
      const computed = getComputedStyle(host);
      for (const name of POPOVER_VARS) {
        const value = computed.getPropertyValue(name).trim();
        if (value) style[name] = value;
      }
    }
    setPopoverStyle(style as CSSProperties);
    setOpen(true);
  };

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (buttonRef.current?.contains(target) || menuRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
        buttonRef.current?.focus();
      }
    };
    const onResize = () => setOpen(false);
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("resize", onResize);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", onResize);
    };
  }, [open]);

  return (
    <span className="na-skin-picker">
      <button
        ref={buttonRef}
        type="button"
        className="icon-button na-nav-icon"
        aria-label="切换皮肤"
        aria-haspopup="menu"
        aria-expanded={open}
        title="切换皮肤"
        onClick={() => (open ? setOpen(false) : openMenu())}
      >
        <Palette size={15} />
      </button>
      {open && popoverStyle
        ? createPortal(
            <div ref={menuRef} className="na-skin-popover" role="menu" aria-label="NexAgent 皮肤" style={popoverStyle}>
              {NEXAGENT_SKINS.map((item) => {
                const selected = item.id === skin;
                return (
                  <button
                    key={item.id}
                    type="button"
                    role="menuitemradio"
                    aria-checked={selected}
                    className="na-skin-option"
                    onClick={() => {
                      onChange(item.id);
                      setOpen(false);
                    }}
                  >
                    <span className="na-skin-swatches" aria-hidden="true">
                      <i style={{ background: item.swatches[0] }} />
                      <i style={{ background: item.swatches[1] }} />
                      <i style={{ background: item.swatches[2] }} />
                    </span>
                    <span className="na-skin-label">{item.label}</span>
                    {selected ? <Check size={14} /> : null}
                  </button>
                );
              })}
              {onCompanionsChange ? (
                <>
                  <div className="na-skin-divider" role="separator" />
                  <button
                    type="button"
                    role="menuitemcheckbox"
                    aria-checked={companionsEnabled !== false}
                    className="na-skin-option"
                    onClick={() => onCompanionsChange(companionsEnabled === false)}
                  >
                    <span className="na-skin-pet-icon" aria-hidden="true">✦</span>
                    <span className="na-skin-label">Claude 玩宠</span>
                    {companionsEnabled !== false ? <Check size={14} /> : null}
                  </button>
                </>
              ) : null}
            </div>,
            document.body,
          )
        : null}
    </span>
  );
}
