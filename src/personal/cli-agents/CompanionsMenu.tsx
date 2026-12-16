import { useEffect, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { Check, PawPrint } from "lucide-react";

// NexAgent used to offer five visual skins here (removed 2026-12-16: one look,
// light/dark follows the system). The menu keeps the composer companions toggle.
export interface CompanionsMenuProps {
  companionsEnabled?: boolean;
  onCompanionsChange(enabled: boolean): void;
}

const POPOVER_VARS = ["--na-paper", "--na-ink", "--na-line", "--na-hover", "--na-soft", "--na-accent"] as const;

export function CompanionsMenu({ companionsEnabled, onCompanionsChange }: CompanionsMenuProps) {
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
        aria-label="桌宠"
        aria-haspopup="menu"
        aria-expanded={open}
        title="桌宠"
        onClick={() => (open ? setOpen(false) : openMenu())}
      >
        <PawPrint size={15} />
      </button>
      {open && popoverStyle
        ? createPortal(
            <div ref={menuRef} className="na-skin-popover" role="menu" aria-label="桌宠" style={popoverStyle}>
              {(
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
              )}
            </div>,
            document.body,
          )
        : null}
    </span>
  );
}
