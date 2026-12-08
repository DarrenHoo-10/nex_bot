import { memo, useEffect, useMemo, useRef, useState, type TouchEvent } from "react";
import { isInterruptRecord, summarizeUserMessage, unwrapPastedContent, type CliSessionKey } from "../../../shared/cli-agents";
import { parseMessageMedia } from "../message-media";
import { parseTeamCard } from "./team";
import type { Block } from "./transcript";

export interface TimelineTurn {
  id: string;
  index: number;
  question: string;
  ts: number;
}

export function stripTimelineMarkdown(raw: string, maxChars: number): string {
  const cleaned = raw
    .replace(/!\[[^\]]*\]\([^)]*\)/g, "[图片]")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/```[\w-]*\n?/g, " ")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/(^|\n)\s{0,3}#{1,6}\s+/g, "$1")
    .replace(/(^|\n)\s*>\s?/g, "$1")
    .replace(/(^|\n)\s*[-*+]\s+/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/\*([^*\n]+)\*/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
  if (cleaned.length <= maxChars) return cleaned;
  return cleaned.slice(0, maxChars - 1).trimEnd() + "…";
}

/** Extracts user-only message anchors (skipping interrupts and internal team cards). */
export function extractTimelineTurns(blocks: readonly Block[]): TimelineTurn[] {
  const turns: TimelineTurn[] = [];
  for (const block of blocks) {
    if (block.kind !== "user") continue;
    if (isInterruptRecord(block.item.text) || parseTeamCard(block.item.text)) continue;
    const unwrapped = unwrapPastedContent(block.item.text);
    const media = parseMessageMedia(unwrapped, true);
    const rawQuestion = summarizeUserMessage(media.images.length ? media.text : unwrapped);
    const question = stripTimelineMarkdown(rawQuestion, 140)
      || (media.images.length || (block.item.images?.length ?? 0) > 0 ? "图片消息" : "消息");
    turns.push({
      id: block.id,
      index: turns.length + 1,
      question,
      ts: block.item.ts,
    });
  }
  return turns;
}

export const MessageTimeline = memo(function MessageTimeline({
  sessionKey,
  turns,
  activeTurnId,
  onJump,
}: {
  sessionKey: CliSessionKey;
  turns: readonly TimelineTurn[];
  activeTurnId: string | null;
  onJump(turnId: string): void;
}) {
  const [previewId, setPreviewId] = useState<string | null>(null);
  const [cardTop, setCardTop] = useState(0);
  const [scrubbing, setScrubbing] = useState(false);
  const railRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const closeTimer = useRef<number | null>(null);
  const scrubTargetRef = useRef<string | null>(null);

  useEffect(() => {
    setPreviewId(null);
    setScrubbing(false);
  }, [sessionKey]);

  useEffect(() => () => {
    if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
  }, []);

  // Keep active dot scrolled into view inside the dot rail only (never scroll ancestor panes).
  useEffect(() => {
    const list = listRef.current;
    if (!activeTurnId || !list || list.scrollHeight <= list.clientHeight + 1) return;
    for (const el of list.querySelectorAll<HTMLElement>("[data-timeline-dot]")) {
      if (el.dataset.timelineDot === activeTurnId) {
        const top = el.offsetTop;
        const bottom = top + el.offsetHeight;
        if (top < list.scrollTop) list.scrollTop = top;
        else if (bottom > list.scrollTop + list.clientHeight) list.scrollTop = bottom - list.clientHeight;
        break;
      }
    }
  }, [activeTurnId]);

  const effectiveActiveId = activeTurnId ?? turns.at(-1)?.id ?? null;
  const previewTurn = useMemo(
    () => (previewId ? turns.find((t) => t.id === previewId) ?? null : null),
    [turns, previewId],
  );

  if (turns.length < 2) return null;

  const cancelClose = () => {
    if (closeTimer.current !== null) {
      window.clearTimeout(closeTimer.current);
      closeTimer.current = null;
    }
  };

  const scheduleClose = (delayMs = 150) => {
    cancelClose();
    closeTimer.current = window.setTimeout(() => {
      setPreviewId(null);
      closeTimer.current = null;
    }, delayMs);
  };

  const positionPreview = (turnId: string, buttonEl: HTMLElement) => {
    setPreviewId(turnId);
    const railRect = railRef.current?.getBoundingClientRect();
    const btnRect = buttonEl.getBoundingClientRect();
    if (railRect) {
      const centerY = btnRect.top - railRect.top + btnRect.height / 2;
      const clamped = Math.max(20, Math.min(centerY, Math.max(20, railRect.height - 20)));
      setCardTop(clamped);
    }
  };

  const openHoverPreview = (turnId: string, buttonEl: HTMLElement) => {
    cancelClose();
    positionPreview(turnId, buttonEl);
  };

  const handleJump = (turnId: string) => {
    cancelClose();
    setPreviewId(null);
    onJump(turnId);
  };

  const dotAtClientY = (clientY: number): { id: string; el: HTMLElement } | null => {
    const list = listRef.current;
    if (!list) return null;
    let best: { id: string; el: HTMLElement; dist: number } | null = null;
    for (const el of list.querySelectorAll<HTMLElement>("[data-timeline-dot]")) {
      const id = el.dataset.timelineDot;
      if (!id) continue;
      const rect = el.getBoundingClientRect();
      const center = rect.top + rect.height / 2;
      const dist = Math.abs(clientY - center);
      if (!best || dist < best.dist) best = { id, el, dist };
    }
    return best ? { id: best.id, el: best.el } : null;
  };

  const handleTouchStart = (event: TouchEvent<HTMLDivElement>) => {
    const touch = event.touches[0];
    if (!touch) return;
    const hit = dotAtClientY(touch.clientY);
    if (!hit) return;
    cancelClose();
    setScrubbing(true);
    scrubTargetRef.current = hit.id;
    positionPreview(hit.id, hit.el);
  };

  const handleTouchMove = (event: TouchEvent<HTMLDivElement>) => {
    const touch = event.touches[0];
    if (!touch) return;
    const hit = dotAtClientY(touch.clientY);
    if (!hit) return;
    if (scrubTargetRef.current !== hit.id) {
      scrubTargetRef.current = hit.id;
      positionPreview(hit.id, hit.el);
    }
  };

  const handleTouchEnd = () => {
    const targetId = scrubTargetRef.current;
    scrubTargetRef.current = null;
    setScrubbing(false);
    if (targetId) {
      onJump(targetId);
      scheduleClose(450);
    }
  };

  return (
    <nav
      ref={railRef}
      className="na-timeline-rail"
      data-scrubbing={scrubbing ? "1" : undefined}
      aria-label="消息时间线"
      onMouseEnter={cancelClose}
      onMouseLeave={() => scheduleClose(150)}
    >
      <div
        ref={listRef}
        className="na-timeline-dots"
        onTouchStart={handleTouchStart}
        onTouchMove={handleTouchMove}
        onTouchEnd={handleTouchEnd}
        onTouchCancel={() => { scrubTargetRef.current = null; setScrubbing(false); scheduleClose(150); }}
      >
        {turns.map((turn) => {
          const isActive = turn.id === effectiveActiveId;
          const isPreview = turn.id === previewId;
          return (
            <button
              key={turn.id}
              type="button"
              className="na-timeline-dot-btn"
              data-timeline-dot={turn.id}
              data-active={isActive ? "1" : undefined}
              data-hovered={isPreview ? "1" : undefined}
              aria-label={`第 ${turn.index} 条用户消息：${turn.question}`}
              aria-current={isActive ? "location" : undefined}
              onMouseEnter={(e) => openHoverPreview(turn.id, e.currentTarget)}
              onFocus={(e) => openHoverPreview(turn.id, e.currentTarget)}
              onClick={() => handleJump(turn.id)}
            >
              <span className="na-timeline-dot" aria-hidden="true" />
            </button>
          );
        })}
      </div>

      {previewTurn ? (
        <button
          type="button"
          className="na-timeline-card"
          style={{ top: `${cardTop}px` }}
          aria-label={`跳转到第 ${previewTurn.index} 条用户消息：${previewTurn.question}`}
          onMouseEnter={cancelClose}
          onMouseLeave={() => scheduleClose(150)}
          onClick={() => handleJump(previewTurn.id)}
        >
          <strong>{previewTurn.question}</strong>
        </button>
      ) : null}
    </nav>
  );
});
