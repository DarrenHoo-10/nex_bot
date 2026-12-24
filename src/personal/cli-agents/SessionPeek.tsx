import { FailureNotice } from "../components/FailureNotice";
// Read-only quick preview ("速览") of a session: anchored popover on desktop,
// bottom sheet on narrow viewports (<=720px). Reads recent items once via HTTP
// without opening a live transcript subscription.
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { Network, Pin, X } from "lucide-react";
import {
  isInterruptRecord,
  stripLeadingMemoryContext,
  summarizeUserMessage,
  unwrapPastedContent,
  type CliItem,
  type CliRequestView,
  type CliSessionKey,
  type CliSessionView,
} from "../../../shared/cli-agents";
import { parseMessageMedia } from "../message-media";
import { cliErrorText, fetchItems } from "./api";
import type { CliAttentionView } from "./attention";
import type { CliBotChoice } from "./ForkDialog";
import { requestBody } from "./notifications";
import { cardState, type RequestRecord } from "./requests";
import { askedSession, sessionStatusLabel, sessionTone } from "./session-model";
import { BotAvatar, dispatchBot } from "./SessionDispatch";
import type { CliStream } from "./stream";
import { parseTeamCard } from "./team";
import { HarnessMark } from "./tokendance/HarnessMark";
import { cachedTranscript } from "./transcript-cache";
import { useReview } from "./WorkbenchReview";
import "./session-peek.css";

export const SESSION_LIST_LAYOUT_EVENT = "nex-session-list-layout";

const PEEK_WIDTH = 380;
const PEEK_MARGIN = 12;
const PEEK_GAP = 8;
const NARROW_MAX_WIDTH = 720;

const THEME_VARS = [
  "--na-paper", "--na-inset", "--na-ink", "--na-muted", "--na-line",
  "--na-hover", "--na-soft", "--na-accent", "--na-accent-hover",
  "--na-accent-solid", "--na-accent-solid-hover", "--na-shadow-float",
] as const;

export interface SessionPeekProps {
  session: CliSessionView;
  title: string;
  anchor: HTMLElement | null;
  stream?: CliStream;
  attention?: CliAttentionView;
  bots?: readonly CliBotChoice[];
  requests?: readonly RequestRecord[];
  now?: number;
  /** Collaboration counts when this session is a live collaboration lead. */
  teamCounts?: { working: number; waiting: number } | null;
  dark?: boolean;
  onOpen(key: CliSessionKey): void;
  /** Provided on desktop (>=1024px) for non-archived sessions. */
  onPin?(key: CliSessionKey): void;
  onClose(): void;
}

export interface PeekMessages {
  lastUser: string | null;
  lastReply: string | null;
}

/** Pulls the latest user message (single-line) and assistant reply (plain text) from items. */
export function extractPeekMessages(items: readonly CliItem[]): PeekMessages {
  let lastUser: string | null = null;
  let lastReply: string | null = null;
  let fallbackReply: string | null = null;

  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    if (lastUser === null && item.kind === "user") {
      if (!isInterruptRecord(item.text) && !parseTeamCard(item.text)) {
        const unwrapped = stripLeadingMemoryContext(unwrapPastedContent(item.text));
        const media = parseMessageMedia(unwrapped, true);
        const raw = summarizeUserMessage(media.images.length ? media.text : unwrapped);
        const line = raw.replace(/\s+/g, " ").trim()
          || (media.images.length || (item.images?.length ?? 0) > 0 ? "[图片]" : "");
        if (line) lastUser = line;
      }
    } else if (lastReply === null && item.kind === "assistant" && item.replyPhase !== "artifact") {
      const text = item.text.trim();
      if (text) {
        if (item.replyPhase !== "commentary") lastReply = text;
        else if (fallbackReply === null) fallbackReply = text;
      }
    }
    if (lastUser !== null && lastReply !== null) break;
  }

  return { lastUser, lastReply: lastReply ?? fallbackReply };
}

function isNarrowViewport(): boolean {
  if (typeof window === "undefined") return false;
  if (typeof window.matchMedia === "function") {
    try {
      if (window.matchMedia(`(max-width: ${NARROW_MAX_WIDTH}px)`).matches) return true;
    } catch { /* fall through */ }
  }
  return window.innerWidth <= NARROW_MAX_WIDTH;
}

function peekStatus(
  session: CliSessionView,
  attention: CliAttentionView | undefined,
  asked: number,
): { tone: string; label: string } {
  if (attention) {
    switch (attention.phase) {
      case "error": return { tone: "failed", label: "出错" };
      case "needs_you": return { tone: "waiting", label: asked > 1 ? `等你处理 ${asked}` : "等你处理" };
      case "decide": return { tone: "waiting", label: "待你决定" };
      case "asked": return { tone: "done", label: "在问你" };
      case "done": return { tone: "done", label: "新结果" };
      case "working": return { tone: "running", label: "运行中" };
      case "dispatched": {
        const count = attention.dispatch?.reworkCount ?? 0;
        return { tone: "bot", label: count > 0 ? `返工 ${count}/2` : "派活中" };
      }
      case "reviewing": return { tone: "muted", label: "待验收" };
      default: break;
    }
  }
  const shown = askedSession(session, asked);
  const tone = sessionTone(shown);
  const label = asked > 1 ? `等你处理 ${asked}` : sessionStatusLabel(shown);
  return { tone, label };
}

function requestSummaryLine(view: CliRequestView): { kind: string; text: string } {
  if (view.kind === "secret-fill" || view.kind === "secret-reveal") {
    return { kind: "密钥请求", text: "有一项密钥请求等你处理" };
  }
  if (view.kind === "question") {
    return { kind: "待回答", text: requestBody(view) };
  }
  return { kind: "待批准", text: requestBody(view) };
}

function readThemeVars(anchor: HTMLElement | null): { vars: CSSProperties; dark: boolean } {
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

const NO_REQUESTS: readonly RequestRecord[] = [];

export function SessionPeek({
  session,
  title,
  anchor,
  stream,
  attention,
  bots,
  requests = NO_REQUESTS,
  now = Date.now(),
  teamCounts,
  dark: explicitDark,
  onOpen,
  onPin,
  onClose,
}: SessionPeekProps) {
  const review = useReview();
  const panelRef = useRef<HTMLDivElement>(null);
  const replyRef = useRef<HTMLDivElement>(null);
  const closedByPointerDown = useRef(false);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const [narrow, setNarrow] = useState(isNarrowViewport);
  const [coords, setCoords] = useState<{ left: number; top: number; width: number } | null>(null);
  const [clamped, setClamped] = useState(false);

  const cached = !review && stream ? cachedTranscript(stream, session.key) : undefined;
  const reviewItems = review ? (review.records[session.key]?.history ?? []) : undefined;
  const [fetched, setFetched] = useState<{ key: CliSessionKey; items: CliItem[] } | null>(null);
  const [loading, setLoading] = useState(() => !review && !cached);
  const [error, setError] = useState("");

  const close = useCallback((restoreFocus = true) => {
    onCloseRef.current();
    if (restoreFocus && anchor?.isConnected) anchor.focus();
  }, [anchor]);

  // Listen to viewport width changes between desktop popover and narrow bottom sheet.
  useEffect(() => {
    const update = () => setNarrow(isNarrowViewport());
    const mq = typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia(`(max-width: ${NARROW_MAX_WIDTH}px)`)
      : null;
    mq?.addEventListener?.("change", update);
    window.addEventListener("resize", update);
    return () => {
      mq?.removeEventListener?.("change", update);
      window.removeEventListener("resize", update);
    };
  }, []);

  // One-off HTTP fetch of recent conversation items; never opens a live subscription.
  useEffect(() => {
    if (review) {
      setLoading(false);
      setError("");
      return;
    }
    const initial = stream ? cachedTranscript(stream, session.key) : undefined;
    setError("");
    setLoading(!initial);
    const controller = new AbortController();
    void fetchItems(session.key, undefined, controller.signal).then(
      (page) => {
        if (controller.signal.aborted) return;
        setFetched({ key: session.key, items: page.items });
        setLoading(false);
      },
      (cause) => {
        if (controller.signal.aborted) return;
        setError(cliErrorText(cause, "读取会话内容失败"));
        setLoading(false);
      },
    );
    return () => controller.abort();
  }, [session.key, review, stream]);

  // Move focus into the peek dialog on open or session change.
  useLayoutEffect(() => {
    panelRef.current?.focus({ preventScroll: true });
  }, [session.key]);

  // Anchor to the right or below the trigger on desktop, staying inside the viewport.
  useLayoutEffect(() => {
    if (narrow) {
      setCoords(null);
      return;
    }
    const position = () => {
      const el = panelRef.current;
      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const width = Math.min(PEEK_WIDTH, Math.max(240, vw - PEEK_MARGIN * 2));
      const maxHeight = Math.max(180, Math.floor(vh * 0.7));
      const height = Math.min(el?.offsetHeight || 320, maxHeight);
      const target = anchor?.closest?.(".cli-row") ?? anchor;
      const box = target?.getBoundingClientRect();
      if (box && (box.width > 0 || box.height > 0)) {
        if (box.right + PEEK_GAP + width + PEEK_MARGIN <= vw) {
          const left = box.right + PEEK_GAP;
          const top = Math.max(PEEK_MARGIN, Math.min(box.top, vh - height - PEEK_MARGIN));
          setCoords({ left, top, width });
          return;
        }
        const left = Math.max(PEEK_MARGIN, Math.min(box.left, vw - width - PEEK_MARGIN));
        const below = vh - box.bottom - PEEK_GAP - PEEK_MARGIN;
        const above = box.top - PEEK_GAP - PEEK_MARGIN;
        const top = below >= height || below >= above
          ? Math.max(PEEK_MARGIN, Math.min(box.bottom + PEEK_GAP, vh - height - PEEK_MARGIN))
          : Math.max(PEEK_MARGIN, box.top - PEEK_GAP - height);
        setCoords({ left, top, width });
        return;
      }
      setCoords({
        left: Math.max(PEEK_MARGIN, Math.round((vw - width) / 2)),
        top: Math.max(PEEK_MARGIN, Math.round((vh - height) / 3)),
        width,
      });
    };
    position();
    const el = panelRef.current;
    const target = anchor?.closest?.(".cli-row") ?? anchor;
    const listRoot = anchor?.closest?.(".cli-list") ?? null;
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(position) : null;
    if (el && observer) observer.observe(el);
    if (target && target !== el && observer) observer.observe(target);
    if (listRoot && listRoot !== el && listRoot !== target && observer) observer.observe(listRoot);
    window.addEventListener("resize", position);
    window.addEventListener("scroll", position, true);
    window.addEventListener(SESSION_LIST_LAYOUT_EVENT, position);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", position);
      window.removeEventListener("scroll", position, true);
      window.removeEventListener(SESSION_LIST_LAYOUT_EVENT, position);
    };
  }, [narrow, anchor, session.key, loading, error, fetched]);

  // Dismiss on Escape or clicking outside (ignoring the anchor so re-trigger toggles cleanly).
  useEffect(() => {
    // Android back may dispatch Escape or click a close button in a dialog above this peek.
    const abovePeek = (target: EventTarget | null) => target instanceof Element &&
      target.closest("dialog[open], [popover], .nb-select-trigger[aria-expanded=true], .modal-backdrop, .na-acc-backdrop, .image-lightbox, .html-preview-overlay");
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || abovePeek(event.target)) return;
      event.preventDefault();
      event.stopPropagation();
      close(true);
    };
    const onOutside = (event: Event) => {
      const target = event.target as Node | null;
      if (!target || abovePeek(target)) return;
      if (panelRef.current?.contains(target)) return;
      if (anchor?.contains(target)) return;
      if (event.type === "click" && closedByPointerDown.current) {
        closedByPointerDown.current = false;
        return;
      }
      if (event.type === "pointerdown") closedByPointerDown.current = true;
      const focusable = target instanceof Element
        && Boolean(target.closest('button, a, input, textarea, select, [tabindex]:not([tabindex="-1"])'));
      close(!focusable);
    };
    document.addEventListener("keydown", onKeyDown, true);
    document.addEventListener("pointerdown", onOutside, true);
    document.addEventListener("click", onOutside, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      document.removeEventListener("pointerdown", onOutside, true);
      document.removeEventListener("click", onOutside, true);
    };
  }, [anchor, close]);

  const items = reviewItems ?? (fetched?.key === session.key ? fetched.items : cached?.items) ?? [];
  const messages = useMemo(() => extractPeekMessages(items), [items]);

  // Only fade the bottom edge when the reply actually exceeds 12 lines.
  useLayoutEffect(() => {
    const el = replyRef.current;
    setClamped(Boolean(el && el.scrollHeight > el.clientHeight + 1));
  }, [messages.lastReply, coords?.width, narrow]);

  const pending = useMemo(
    () => requests.filter((record) => cardState(record, now) === "pending"),
    [requests, now],
  );
  const status = peekStatus(session, attention, pending.length);
  const shown = askedSession(session, pending.length);
  const engineTone = pending.length > 0 ? "waiting" : sessionTone(shown);
  const dispatch = attention?.dispatch;
  const dispatcher = dispatch ? dispatchBot(dispatch.botId, bots) : undefined;
  const theme = useMemo(() => readThemeVars(anchor), [anchor]);
  const isDark = explicitDark ?? theme.dark;

  const style: CSSProperties = narrow
    ? theme.vars
    : { ...theme.vars, ...(coords ? { left: coords.left, top: coords.top, width: coords.width } : {}) };

  const content = (
    <>
      {narrow ? (
        <div
          className="na-peek-backdrop"
          data-dark={isDark ? "1" : "0"}
          aria-hidden="true"
        />
      ) : null}
      <div
        ref={panelRef}
        className="na-peek"
        role="dialog"
        aria-modal={narrow ? "true" : undefined}
        aria-label={`速览：${title}`}
        data-layout={narrow ? "sheet" : "anchored"}
        data-dark={isDark ? "1" : "0"}
        tabIndex={-1}
        style={style}
        onKeyDown={(event) => {
          if (event.key === " " && event.target === panelRef.current) {
            event.preventDefault();
            close(true);
          }
        }}
      >
        <header className="na-peek-head">
          <div className="na-peek-title-row">
            <span className={`na-engine ${session.engine}`} data-tone={engineTone}>
              <HarnessMark agentId={session.engine} size="sm" />
            </span>
            <strong className="na-peek-title" title={title}>{title}</strong>
            <button
              type="button"
              className="na-peek-close"
              aria-label="关闭速览"
              onClick={() => close(true)}
            >
              <X size={14} />
            </button>
          </div>
          <div className="na-peek-meta-row">
            <span className="na-peek-chip" data-tone={status.tone}>{status.label}</span>
            {dispatcher ? (
              <span className="na-peek-owner" title={dispatcher.name}>
                <BotAvatar bot={dispatcher} bots={bots} />
                <span>{dispatcher.name}</span>
              </span>
            ) : null}
          </div>
        </header>

        <div className="na-peek-body">
          {dispatch ? (
            <div className="na-peek-dispatch">
              <div className="na-peek-dispatch-line">
                <span className="na-peek-dispatch-title" title={dispatch.title}>{dispatch.title}</span>
                {dispatch.reworkCount > 0 ? (
                  <span className="na-peek-dispatch-rework">返工 {dispatch.reworkCount}/2</span>
                ) : null}
              </div>
              {dispatch.status === "needs_user" && dispatch.question?.trim() ? (
                <p className="na-peek-dispatch-question">{dispatch.question}</p>
              ) : null}
            </div>
          ) : null}

          {attention?.phase === "error" && attention.error?.trim() ? (
            <div className="na-peek-error" role="alert"><FailureNotice text={attention.error}/></div>
          ) : null}

          {pending.length > 0 ? (
            <div className="na-peek-requests" aria-label="待处理请求">
              {pending.map((record) => {
                const line = requestSummaryLine(record.view);
                return (
                  <div key={record.view.id} className="na-peek-request-row">
                    <span className="na-peek-request-kind">{line.kind}</span>
                    <span className="na-peek-request-summary" title={line.text}>{line.text}</span>
                  </div>
                );
              })}
            </div>
          ) : null}

          <div className="na-peek-messages">
            {loading ? (
              <div className="na-peek-skeleton" role="status" aria-busy="true" aria-label="正在读取会话内容">
                <span />
                <span />
                <span />
                <span />
              </div>
            ) : error && !messages.lastUser && !messages.lastReply ? (
              <p className="na-peek-error" role="alert">{error}</p>
            ) : (
              <>
                {messages.lastUser ? (
                  <p className="na-peek-user" title={messages.lastUser}>{messages.lastUser}</p>
                ) : null}
                {messages.lastReply ? (
                  <div
                    ref={replyRef}
                    className="na-peek-reply"
                    data-clamped={clamped ? "1" : undefined}
                  >
                    {messages.lastReply}
                  </div>
                ) : null}
                {!messages.lastUser && !messages.lastReply ? (
                  <p className="na-peek-empty">暂无对话内容</p>
                ) : null}
                {error ? <p className="na-peek-error" role="alert">{error}</p> : null}
              </>
            )}
          </div>

          {teamCounts ? (
            <div className="na-peek-team">
              <Network size={13} aria-hidden="true" />
              <span>{teamCounts.working} 个工作中 · {teamCounts.waiting} 个等待</span>
            </div>
          ) : null}
        </div>

        <footer className="na-peek-foot">
          {onPin ? (
            <button
              type="button"
              className="na-peek-btn"
              onClick={() => {
                onCloseRef.current();
                onPin(session.key);
              }}
            >
              <Pin size={13} aria-hidden="true" />
              <span>在右侧打开</span>
            </button>
          ) : null}
          <button
            type="button"
            className="na-peek-btn is-primary"
            onClick={() => {
              onCloseRef.current();
              onOpen(session.key);
            }}
          >
            打开
          </button>
        </footer>
      </div>
    </>
  );

  return typeof document !== "undefined" ? createPortal(content, document.body) : null;
}
