// Desktop-only lightweight hover/focus overview card for sidebar main rows.
// Reuses the existing SessionPeek floating surface tokens (`--na-paper`, `--na-line`, `--na-shadow-float`).
// Uses only already-loaded list data (zero extra network requests) and `pointer-events: none` so it never blocks clicks.
import { Fragment, useLayoutEffect, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import type { HoverCardModel } from "./session-overview";
import { AGENT_LABEL } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";
import "./session-peek.css";

const CARD_WIDTH = 304;
const CARD_MARGIN = 12;
const CARD_GAP = 10;

const THEME_VARS = [
  "--na-paper", "--na-inset", "--na-ink", "--na-muted", "--na-line",
  "--na-hover", "--na-soft", "--na-accent", "--na-warn", "--na-danger",
  "--na-shadow-float",
] as const;

function readHoverThemeVars(anchor: HTMLElement | null): { vars: CSSProperties; dark: boolean } {
  const host = anchor?.closest(".cli-app") ?? (typeof document !== "undefined" ? document.querySelector(".cli-app") : null);
  const vars: Record<string, string> = {};
  if (host && typeof getComputedStyle === "function") {
    const computed = getComputedStyle(host);
    for (const name of THEME_VARS) {
      const value = computed.getPropertyValue(name).trim();
      if (value) vars[name] = value;
    }
  }
  const dark = (
    (typeof document !== "undefined" ? document.documentElement.dataset.dark : undefined) ??
    host?.getAttribute("data-dark")
  ) === "1";
  return { vars: vars as CSSProperties, dark };
}

export interface SessionHoverCardProps {
  model: HoverCardModel;
  anchor: HTMLElement | null;
}

export function SessionHoverCard({ model, anchor }: SessionHoverCardProps) {
  const cardRef = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    if (!anchor || typeof window === "undefined") {
      setPos(null);
      return;
    }
    const update = () => {
      if (!anchor.isConnected) return;
      const rect = anchor.getBoundingClientRect();
      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const width = Math.min(CARD_WIDTH, vw - CARD_MARGIN * 2);
      const height = cardRef.current?.offsetHeight || 180;
      let left = rect.right + CARD_GAP;
      if (left + width > vw - CARD_MARGIN) {
        const flipped = rect.left - width - CARD_GAP;
        left = flipped >= CARD_MARGIN ? flipped : Math.max(CARD_MARGIN, vw - width - CARD_MARGIN);
      }
      const top = Math.max(CARD_MARGIN, Math.min(rect.top, vh - height - CARD_MARGIN));
      setPos({ left: Math.round(left), top: Math.round(top) });
    };
    update();
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [anchor, model]);

  if (!anchor || typeof document === "undefined") return null;
  const { vars, dark } = readHoverThemeVars(anchor);
  const style: CSSProperties = {
    ...vars,
    left: pos ? pos.left : -9999,
    top: pos ? pos.top : -9999,
    opacity: pos ? 1 : 0,
  };

  return createPortal(
    <div
      ref={cardRef}
      className="na-peek na-hover-card"
      role="tooltip"
      data-dark={dark ? "1" : undefined}
      style={style}
    >
      <div className="na-hover-head">
        <span className="na-hover-title-row">
          <HarnessMark agentId={model.engine} size="sm" />
          <span className="na-hover-title">{model.title}</span>
        </span>
        {(model.project || model.timeText) ? (
          <span className="na-hover-meta">
            <span>{AGENT_LABEL[model.engine]}</span>
            {model.project ? <span>· {model.project}</span> : null}
            {model.timeText ? <span>· {model.timeText}</span> : null}
          </span>
        ) : null}
      </div>

      {(model.doing || model.doingBrief) ? (
        <div className="na-hover-field">
          <span className="na-hover-label">当前进展</span>
          {model.doing ? <p className="na-hover-value">{model.doing}</p> : null}
          {model.doingBriefItems?.length ? (
            <p className="na-hover-value na-hover-brief">
              {model.doingBriefItems.map((item, idx) => (
                <Fragment key={idx}>
                  {idx > 0 ? " · " : null}
                  {item.waiting ? <span className="na-hover-waiting">{item.text}</span> : item.text}
                </Fragment>
              ))}
            </p>
          ) : model.doingBrief ? (
            <p className="na-hover-value na-hover-brief">{model.doingBrief}</p>
          ) : null}
        </div>
      ) : null}

      {model.remaining ? (
        <div className="na-hover-field">
          <span className="na-hover-label">还差什么</span>
          <p className="na-hover-value">{model.remaining}</p>
        </div>
      ) : null}

      {model.subtasks.length > 0 ? (
        <div className="na-hover-subtasks">
          <span className="na-hover-label">子任务</span>
          <ul>
            {model.subtasks.map((sub) => (
              <li key={sub.key}>
                <span className="na-hover-sub-dot" data-tone={sub.tone} aria-hidden />
                <span className="na-hover-sub-title">{sub.title}</span>
                <span className="na-hover-sub-status" data-tone={sub.tone}>{sub.statusLabel}</span>
              </li>
            ))}
          </ul>
          {model.moreSubtasks > 0 ? (
            <span className="na-hover-more">另有 {model.moreSubtasks} 个子任务</span>
          ) : null}
        </div>
      ) : null}
    </div>,
    document.body,
  );
}
