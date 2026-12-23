import { useEffect, useState, type ComponentProps, type CSSProperties, type ReactNode } from "react";

// Keep the width saved by earlier NexAgent clients when switching directories.
const widthKey = "nexagent.railWidth";
const minimum = 268;
const maximum = 520;
// At the Windows client's minimum width the native caption and session actions
// share a row. Reserve space for both and for a readable title in either mode.
function widthLimit() {
  const available = window.innerWidth;
  // Above the drawer breakpoint leave room for a docked inspector, even in NexAgent.
  const reserve = available > 1040 ? 340 + 296 + 28 : 460;
  return Math.max(minimum, Math.min(maximum, Math.floor(available * .47), available - reserve));
}

function readWidth() {
  try {
    const saved = Number(localStorage.getItem(widthKey));
    if (Number.isFinite(saved) && saved > 0) return Math.max(minimum, Math.min(maximum, Math.round(saved)));
  } catch { /* Storage may be disabled in a webview. */ }
  return 320;
}

interface Props extends ComponentProps<"div"> {
  sidebar: ReactNode;
  collapsed: boolean;
  resizable: boolean;
}

/** Keep drag updates local to the grid, without rerendering the transcript or writing storage on every move. */
export function WorkspaceFrame({ sidebar, collapsed, resizable, className = "", children, ...props }: Props) {
  const [preferred, setPreferred] = useState(readWidth);
  const [limit, setLimit] = useState(widthLimit);
  const open = resizable && !collapsed;
  useEffect(() => {
    const update = () => setLimit(widthLimit());
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, []);
  // Narrowing the window temporarily must not overwrite the preferred width.
  const width = Math.min(preferred, limit);
  const clamp = (value: number) => Math.max(minimum, Math.min(limit, Math.round(value)));
  function save(value: number) {
    try { localStorage.setItem(widthKey, String(value)); } catch { /* Keep the current layout. */ }
  }
  return <div {...props} className={`app rk-workspace workspace-frame ${className}`} data-left={collapsed ? "closed" : "open"}
    style={resizable ? { ...props.style, ...(open ? { "--lw": `${width}px` } : {}), "--lw-open": `${width}px` } as CSSProperties : props.style}>
    {sidebar}
    {open && <div className="na-resize" role="separator" aria-label="调整会话栏宽度" aria-orientation="vertical"
      aria-valuemin={minimum} aria-valuemax={limit} aria-valuenow={width} tabIndex={0}
      onPointerDown={event => {
        if (!event.isPrimary || event.button !== 0) return;
        event.currentTarget.setPointerCapture(event.pointerId);
        event.preventDefault();
      }}
      onPointerMove={event => {
        if (event.currentTarget.hasPointerCapture(event.pointerId)) {
          const left = event.currentTarget.parentElement?.getBoundingClientRect().left ?? 0;
          setPreferred(clamp(event.clientX - left));
        }
      }}
      onLostPointerCapture={() => save(preferred)}
      onKeyDown={event => {
        if (event.key !== "ArrowRight" && event.key !== "ArrowLeft") return;
        event.preventDefault();
        const next = clamp(width + (event.key === "ArrowRight" ? 12 : -12));
        setPreferred(next);
        save(next);
      }} />}
    {children}
  </div>;
}
