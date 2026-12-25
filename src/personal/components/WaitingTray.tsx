// Mobile floating "等你处理" tray sitting above the bottom Bot / Agent switcher.
// Renders nothing when no waiting items exist (zero height, zero hit area).
import { useEffect, useRef, useState } from "react";
import type { RecordRow } from "../api";
import { AgentAvatar } from "./AgentAvatar";
import { PlushTabMark } from "./WorkspaceTabs";
import { isTextInput } from "../ui/keep-keyboard";
import {
  formatWaitingCountBadge,
  type WaitingQueueItem,
} from "../cli-agents/waiting-queue";
import type { WaitingTransientNotice } from "../cli-agents/use-waiting-queue";

export interface WaitingTrayProps {
  item: WaitingQueueItem | null;
  count: number;
  truncated: boolean;
  bots: readonly RecordRow[];
  connected: boolean;
  /** True when any sheet, modal, search bar, or "我的" view should suppress the tray. */
  suppressed: boolean;
  transientNotice: WaitingTransientNotice;
  onOpen(item: WaitingQueueItem, opener: HTMLElement): void;
  onRestoreSnoozed(): void;
}

function useKeyboardOpen(enabled: boolean): boolean {
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (!enabled) {
      setOpen(false);
      return;
    }
    const update = () => {
      const textFocused = isTextInput(document.activeElement);
      const vv = window.visualViewport;
      const shrunk = vv ? window.innerHeight - vv.height > 120 : false;
      setOpen(textFocused || shrunk);
    };
    update();
    document.addEventListener("focusin", update, true);
    document.addEventListener("focusout", update, true);
    window.visualViewport?.addEventListener("resize", update);
    return () => {
      document.removeEventListener("focusin", update, true);
      document.removeEventListener("focusout", update, true);
      window.visualViewport?.removeEventListener("resize", update);
    };
  }, [enabled]);

  return open;
}

const EXIT_MS = 200;

export function WaitingTray({
  item,
  count,
  truncated,
  bots,
  connected,
  suppressed,
  transientNotice,
  onOpen,
  onRestoreSnoozed,
}: WaitingTrayProps) {
  const keyboardOpen = useKeyboardOpen(!suppressed);
  const visible = Boolean(item && !suppressed && !keyboardOpen);

  // Keep the exiting item mounted briefly for the 200ms fade-out, then unmount completely.
  const [rendered, setRendered] = useState<{ item: WaitingQueueItem; count: number; truncated: boolean } | null>(
    () => (visible && item ? { item, count, truncated } : null),
  );
  const [exiting, setExiting] = useState(false);
  const exitTimerRef = useRef<number | undefined>(undefined);

  useEffect(() => {
    if (exitTimerRef.current !== undefined) {
      window.clearTimeout(exitTimerRef.current);
      exitTimerRef.current = undefined;
    }
    if (visible && item) {
      setExiting(false);
      setRendered({ item, count, truncated });
      return;
    }
    if (rendered) {
      setExiting(true);
      exitTimerRef.current = window.setTimeout(() => {
        exitTimerRef.current = undefined;
        setRendered(null);
        setExiting(false);
      }, EXIT_MS);
    }
    return () => {
      if (exitTimerRef.current !== undefined) {
        window.clearTimeout(exitTimerRef.current);
        exitTimerRef.current = undefined;
      }
    };
  }, [visible, item, count, truncated]);

  const showNotice = !rendered && !suppressed && !keyboardOpen && Boolean(transientNotice);

  if (!rendered && !showNotice) return null;

  if (showNotice && transientNotice) {
    return (
      <div className="waiting-tray-say" role="status" aria-live="polite">
        {transientNotice.kind === "later" ? (
          <button type="button" className="waiting-tray-say-btn" onClick={onRestoreSnoozed}>
            放到稍后的 {transientNotice.count} 件 · 放回
          </button>
        ) : (
          <span className="waiting-tray-say-text">都处理完了</span>
        )}
      </div>
    );
  }

  if (!rendered) return null;
  const shown = rendered.item;
  const badge = formatWaitingCountBadge(rendered.count, rendered.truncated);
  const ariaCount = rendered.truncated ? "30+ 件" : `${rendered.count} 件`;

  return (
    <button
      type="button"
      className={`waiting-tray${exiting ? " is-exiting" : ""}`}
      data-disconnected={!connected ? "1" : undefined}
      aria-label={`${ariaCount}等你处理：${shown.title}，${shown.summaryLine}`}
      onClick={(event) => {
        if (!exiting) onOpen(shown, event.currentTarget);
      }}
    >
      <span className="waiting-tray-avatar" aria-hidden="true">
        {shown.side === "bot" || shown.bot ? (
          <AgentAvatar bot={shown.bot} allBots={bots as RecordRow[]} size={38} showBadge={false} />
        ) : (
          <PlushTabMark variant="agent" size={38} />
        )}
      </span>
      <span className="waiting-tray-copy">
        <small className="waiting-tray-who">{shown.title}</small>
        <span className="waiting-tray-line">{shown.summaryLine}</span>
      </span>
      {badge ? <span className="waiting-tray-count">{badge}</span> : null}
    </button>
  );
}
