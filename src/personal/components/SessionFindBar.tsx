import { useEffect, useRef } from "react";
import { ArrowDown, ArrowUp, History, LoaderCircle, Search, X } from "lucide-react";
import { findHighlightSpans, formatFindCount, isMacDesktop, isSessionFindShortcut } from "../transcript-search";
import "./session-find.css";

type HighlightRegistryLike = {
  set(name: string, highlight: unknown): void;
  delete(name: string): void;
};
type HighlightCtor = new (...ranges: AbstractRange[]) => unknown;

const HIGHLIGHT_KEY = "session-find";
const HIGHLIGHT_ACTIVE_KEY = "session-find-active";
const MAX_TOTAL_RANGES = 400;
const SKIP_HIGHLIGHT_SELECTOR = ".na-reply-actions, .na-user-actions, .na-original, .na-byline, button";

function cssHighlights(): { registry: HighlightRegistryLike; Ctor: HighlightCtor } | null {
  const registry = (globalThis.CSS as { highlights?: HighlightRegistryLike } | undefined)?.highlights;
  const Ctor = (globalThis as { Highlight?: HighlightCtor }).Highlight;
  if (!registry || typeof Ctor !== "function") return null;
  return { registry, Ctor };
}

/** Clears all inline CSS Custom Highlights created by in-session search. */
export function clearTranscriptHighlights(): void {
  const api = cssHighlights();
  if (!api) return;
  api.registry.delete(HIGHLIGHT_KEY);
  api.registry.delete(HIGHLIGHT_ACTIVE_KEY);
}

/**
 * Highlights all matched spans inside `[data-find-id]` elements within `container`
 * using the CSS Custom Highlight API (zero DOM mutation, safe with React and Markdown).
 * Returns the first matched element inside the active hit (useful for precise scrolling).
 */
export function applyTranscriptHighlights(
  container: HTMLElement | null,
  matchedIds: ReadonlySet<string>,
  activeId: string | null,
  query: string,
): Element | null {
  const api = cssHighlights();
  if (!container || !query.trim() || !matchedIds.size) {
    clearTranscriptHighlights();
    return null;
  }
  const doc = container.ownerDocument;
  const otherRanges: Range[] = [];
  const activeRanges: Range[] = [];
  let activeAnchor: Element | null = null;
  let totalRanges = 0;

  const nodes = container.querySelectorAll<HTMLElement>("[data-find-id]");
  for (const el of nodes) {
    const id = el.dataset.findId;
    if (!id || !matchedIds.has(id)) continue;
    const isActive = id === activeId;
    if (!api && !isActive) continue;
    if (totalRanges >= MAX_TOTAL_RANGES && !isActive) continue;

    const textNodes: { node: Text; start: number; end: number }[] = [];
    let fullText = "";
    const walker = doc.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    for (let current = walker.nextNode(); current; current = walker.nextNode()) {
      const textNode = current as Text;
      const value = textNode.nodeValue ?? "";
      if (!value) continue;
      const parent = textNode.parentElement;
      if (parent?.closest(SKIP_HIGHLIGHT_SELECTOR)) continue;
      const start = fullText.length;
      fullText += value;
      textNodes.push({ node: textNode, start, end: fullText.length });
    }
    if (!fullText) continue;

    const spans = findHighlightSpans(fullText, query);
    if (!spans.length) continue;

    let nodeIdx = 0;
    for (const span of spans) {
      if (totalRanges >= MAX_TOTAL_RANGES && !isActive) break;
      while (nodeIdx < textNodes.length && textNodes[nodeIdx]!.end <= span.start) nodeIdx += 1;
      let startInfo: { node: Text; offset: number } | null = null;
      let endInfo: { node: Text; offset: number } | null = null;

      for (let i = nodeIdx; i < textNodes.length; i += 1) {
        const entry = textNodes[i]!;
        if (!startInfo && entry.end > span.start) {
          startInfo = { node: entry.node, offset: Math.max(0, span.start - entry.start) };
        }
        if (entry.end >= span.end) {
          endInfo = { node: entry.node, offset: Math.max(0, span.end - entry.start) };
          break;
        }
      }
      if (!startInfo || !endInfo) continue;

      if (isActive && !activeAnchor) {
        activeAnchor = startInfo.node.parentElement;
      }
      if (!api) break;

      try {
        const range = doc.createRange();
        range.setStart(startInfo.node, startInfo.offset);
        range.setEnd(endInfo.node, endInfo.offset);
        if (isActive) activeRanges.push(range);
        else otherRanges.push(range);
        totalRanges += 1;
      } catch {
        // Ignore stale text offset ranges during concurrent updates.
      }
    }
  }

  if (api) {
    if (otherRanges.length) api.registry.set(HIGHLIGHT_KEY, new api.Ctor(...otherRanges));
    else api.registry.delete(HIGHLIGHT_KEY);
    if (activeRanges.length) api.registry.set(HIGHLIGHT_ACTIVE_KEY, new api.Ctor(...activeRanges));
    else api.registry.delete(HIGHLIGHT_ACTIVE_KEY);
  }
  return activeAnchor;
}

/**
 * Listens for PC find shortcut (`Ctrl+F` on Windows/Linux, `Command+F` on macOS)
 * while `enabled` is true. Yields to terminal search (`.cli-term`) and open dialogs.
 */
export function useSessionFindShortcut(enabled: boolean, onOpen: (selectedText: string) => void): void {
  const onOpenRef = useRef(onOpen);
  onOpenRef.current = onOpen;

  useEffect(() => {
    if (!enabled) return;
    const mac = isMacDesktop();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (!isSessionFindShortcut(event, mac)) return;
      const target = event.target;
      if (target instanceof Element) {
        if (target.closest(".cli-term, dialog, .modal-backdrop, [role='dialog']")) return;
      }
      event.preventDefault();
      let selected = "";
      try {
        const raw = window.getSelection?.()?.toString().trim() ?? "";
        if (raw && raw.length <= 120 && !raw.includes("\n") && !raw.includes("\r")) {
          selected = raw;
        }
      } catch {
        // ignore selection errors
      }
      onOpenRef.current(selected);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [enabled]);
}

export interface SessionFindBarProps {
  query: string;
  onQuery(value: string): void;
  index: number;
  total: number;
  /** Increment to re-focus and select the input when Ctrl/Cmd+F is pressed while already open. */
  focusNonce: number;
  onStep(direction: 1 | -1): void;
  onClose(): void;
  hasOlder?: boolean;
  loadingOlder?: boolean;
  onLoadOlder?(): void;
}

export function SessionFindBar({
  query,
  onQuery,
  index,
  total,
  focusNonce,
  onStep,
  onClose,
  hasOlder = false,
  loadingOlder = false,
  onLoadOlder,
}: SessionFindBarProps) {
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    el.select();
  }, [focusNonce]);

  const label = formatFindCount(query, index, total);
  const empty = Boolean(query.trim()) && total === 0;

  return (
    <div role="search" aria-label="在会话中查找" className="session-find" data-testid="session-find-bar">
      <Search size={14} className="session-find-icon" aria-hidden="true" />
      <input
        ref={inputRef}
        type="text"
        value={query}
        onChange={(e) => onQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
          if (e.key === "Enter") {
            e.preventDefault();
            if (total > 0) onStep(e.shiftKey ? -1 : 1);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            onClose();
          }
        }}
        placeholder="在会话中查找…"
        aria-label="在会话中查找"
        spellCheck={false}
        autoComplete="off"
        autoCapitalize="off"
      />
      {label ? (
        <span aria-live="polite" className="session-find-count" data-empty={empty ? "1" : undefined}>
          {label}
        </span>
      ) : null}
      {hasOlder && onLoadOlder ? (
        <button
          type="button"
          className="session-find-older"
          title="加载更早的记录以扩大搜索范围"
          aria-label="加载更早记录"
          disabled={loadingOlder}
          onClick={onLoadOlder}
        >
          {loadingOlder ? <LoaderCircle size={12} className="session-find-spin" aria-hidden="true" /> : <History size={12} aria-hidden="true" />}
          <span>更早</span>
        </button>
      ) : null}
      <button
        type="button"
        className="session-find-btn"
        aria-label="上一处"
        title="上一处 (Shift+Enter)"
        disabled={total <= 0}
        onClick={() => onStep(-1)}
      >
        <ArrowUp size={14} aria-hidden="true" />
      </button>
      <button
        type="button"
        className="session-find-btn"
        aria-label="下一处"
        title="下一处 (Enter)"
        disabled={total <= 0}
        onClick={() => onStep(1)}
      >
        <ArrowDown size={14} aria-hidden="true" />
      </button>
      <button
        type="button"
        className="session-find-btn"
        aria-label="关闭查找"
        title="关闭 (Esc)"
        onClick={onClose}
      >
        <X size={14} aria-hidden="true" />
      </button>
    </div>
  );
}
