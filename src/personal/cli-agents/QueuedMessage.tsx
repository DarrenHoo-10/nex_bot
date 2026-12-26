import { userErrorText } from "../../lib/http-errors";
import { createPortal } from "react-dom";
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ComponentProps } from "react";
import { Check, CornerDownRight, Film, MessageCirclePlus, MoreHorizontal, Paperclip, Pencil, RotateCcw, Trash2, X, type LucideIcon } from "lucide-react";
import { CLI_ERROR_TEXT, isCliErrorCode, parseSentAnnotations, splitCliPastes, stripLeadingMemoryContext, unwrapPastedContent } from "../../../shared/cli-agents";
import { parseMessageMedia } from "../message-media";
import { extractRestoredAttachments, type RestoredAttachment } from "./composer-additions";
import { UserMessageContent } from "./UserMessageContent";
import { CliApiError, cliErrorText, type CliQueueEntry } from "./api";
import "./QueuedMessage.css";

export interface QueuedMessageProps {
  entry: CliQueueEntry;
  engine: string;
  online?: boolean;
  steerLabel?: string;
  turnId?: string;
  onTurnNode?(id: string, node: HTMLElement | null): void;
  flash?: boolean;
  onSteer?(id: string, version: number): Promise<unknown>;
  onRetry?(id: string, version: number, text: string): Promise<unknown>;
  onEdit?(id: string, version: number, text: string): Promise<unknown>;
  onWithdraw?(id: string, version: number): Promise<unknown>;
  onOpenInSide?(entry: CliQueueEntry): Promise<unknown>;
  onEditingChange?(editing: boolean): void;
}

export interface QueueTrayProps {
  entries: readonly CliQueueEntry[];
  engine: string;
  steerLabel?: string;
  paused?: boolean;
  pauseReason?: string;
  online?: boolean;
  error?: string;
  onDismissError?(): void;
  onResume?(): Promise<unknown>;
  onSteer?(id: string, version: number): Promise<unknown>;
  onRetry?(id: string, version: number, text: string): Promise<unknown>;
  onEdit?(id: string, version: number, text: string): Promise<unknown>;
  onWithdraw?(id: string, version: number): Promise<unknown>;
  onOpenInSide?(entry: CliQueueEntry): Promise<unknown>;
}

const statusLabels = {
  pending: "排队中", claimed: "已发送", uncertain: "发送失败", failed: "发送失败",
  sent: "已发送", confirmed: "已发送", withdrawn: "已撤销",
} satisfies Record<CliQueueEntry["status"], string>;

const queuePauseReasons: Record<string, string> = {
  stopped: "（已停止）", uncertain: "（有失败条目）", failed: "（有失败条目）", device_offline: "（电脑离线）",
};

/** Queue arrow icon matching the docked composer tray design. */
function QueueIcon({ size = 15 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.45" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M3 3.75v5.5a1.5 1.5 0 0 0 1.5 1.5h7" />
      <path d="M9.5 8.5 11.75 10.75 9.5 13" />
      <path d="M6.5 3.75h6.5" />
      <path d="M6.5 6.75h6.5" />
    </svg>
  );
}

/** Single-line readable summary of a queued message (unwrapping pasted cards, annotations, and media URLs). */
export function queuePreviewText(raw: string, pasteRanges?: CliQueueEntry["pasteRanges"]): string {
  const { text, pastes } = splitCliPastes(raw, pasteRanges);
  const unwrapped = stripLeadingMemoryContext(unwrapPastedContent(text));
  const { text: mediaText, images } = parseMessageMedia(unwrapped, true);
  const caption = images.length ? mediaText : unwrapped;
  const { text: bodyText, annotations } = caption ? parseSentAnnotations(caption) : { text: "", annotations: [] };
  const parts: string[] = [];
  if (images.length) {
    const videos = images.filter(item => item.kind === "video").length;
    const pics = images.length - videos;
    if (pics > 0) parts.push(pics > 1 ? `[图片×${pics}]` : "[图片]");
    if (videos > 0) parts.push(videos > 1 ? `[视频×${videos}]` : "[视频]");
  }
  const cleanText = (annotations.length ? bodyText : caption).replace(/\s+/g, " ").trim();
  if (cleanText) parts.push(cleanText);
  if (pastes.length) parts.push(`${pastes.length} 段粘贴文本`);
  if (annotations.length) parts.push(`${annotations.length} 条注释`);
  return parts.join(" ") || raw.replace(/\s+/g, " ").trim();
}

function Action({ icon: Icon, label, type = "button", ...props }: ComponentProps<"button"> & { icon: LucideIcon; label: string }) {
  return <button {...props} type={type} title={label} aria-label={label}>
    <Icon size={15} strokeWidth={1.75} aria-hidden="true" />
  </button>;
}

/**
 * Handoff bubble inside the transcript (shown once Core has taken an entry
 * and before the CLI's native user record arrives, with no queue mutation controls).
 */
export function QueuedMessage({ entry, turnId, onTurnNode, flash = false }: QueuedMessageProps) {
  if (entry.status === "withdrawn") return null;
  return (
    <article
      ref={turnId && onTurnNode ? (node) => onTurnNode(turnId, node) : undefined}
      className="na-queue-delivered cli-msg is-user"
      data-turn-id={turnId}
      data-timeline-flash={flash ? "1" : undefined}
      data-testid={entry.version === 0 ? "cli-user-echo" : undefined}
    >
      <UserMessageContent text={entry.text} pasteRanges={entry.pasteRanges} messageKey={`queue:${entry.id}`} />
    </article>
  );
}

/**
 * Docked queue tray tucked directly above the NexAgent composer.
 */
export function QueueTray({
  entries,
  engine,
  steerLabel,
  paused,
  pauseReason,
  online = true,
  error,
  onDismissError,
  onResume,
  onSteer,
  onRetry,
  onEdit,
  onWithdraw,
  onOpenInSide,
}: QueueTrayProps) {
  if (!entries.length && !paused && !error) return null;
  return (
    <div className="na-queue-tray" role="region" aria-label="排队消息" data-testid="na-queue-tray">
      {paused ? (
        <div className="na-queued-paused" role="status">
          <span>队列已暂停{queuePauseReasons[pauseReason ?? ""] ?? ""}</span>
          {onResume ? <button type="button" disabled={!online} onClick={() => void onResume()}>继续队列</button> : null}
        </div>
      ) : null}
      {error ? (
        <div className="na-queue-tray-error" role="alert">
          <span>{error}</span>
          {onDismissError ? <button type="button" onClick={onDismissError}>关闭</button> : null}
        </div>
      ) : null}
      {entries.length > 0 ? (
        <div className="na-queue-list">
          {entries.map((entry) => (
            <QueueTrayRow
              key={entry.clientMessageId ?? entry.id}
              entry={entry}
              engine={engine}
              online={online}
              steerLabel={steerLabel}
              onSteer={onSteer}
              onRetry={onRetry}
              onEdit={onEdit}
              onWithdraw={onWithdraw}
              onOpenInSide={onOpenInSide}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}

interface QueueDraft {
  text: string;
  raw: string;
  initialText: string;
  attachments: RestoredAttachment[];
  version: number;
  status: CliQueueEntry["status"];
}

function composeDraftText(draft: QueueDraft): string {
  if (draft.attachments.length === 0) return draft.text.trim();
  if (draft.text === draft.initialText) return draft.raw.trim();
  return [draft.text.trim(), ...draft.attachments.map((item) => item.reference)].filter(Boolean).join("\n\n");
}

function QueueTrayRow({
  entry,
  engine,
  online = true,
  steerLabel,
  onSteer,
  onRetry,
  onEdit,
  onWithdraw,
  onOpenInSide,
}: Omit<QueuedMessageProps, "onEditingChange">) {
  const [draft, setDraft] = useState<QueueDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [conflictVersion, setConflictVersion] = useState<number | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [menuStyle, setMenuStyle] = useState<CSSProperties>();
  const field = useRef<HTMLTextAreaElement>(null);
  const rowRef = useRef<HTMLDivElement>(null);
  const moreBtn = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const restoreFocus = useRef(false);

  const editing = draft !== null;
  useLayoutEffect(() => {
    if (editing) {
      const input = field.current;
      input?.focus();
      input?.setSelectionRange(input.value.length, input.value.length);
      return;
    }
    if (restoreFocus.current) {
      (moreBtn.current ?? rowRef.current)?.focus({ preventScroll: true });
      restoreFocus.current = false;
    }
  }, [editing]);

  const mutable = entry.version > 0 && conflictVersion !== entry.version && (entry.status === "pending" || entry.status === "failed");
  const withdrawable = mutable || (entry.version > 0 && conflictVersion !== entry.version && entry.status === "uncertain");
  const stale = !busy && draft && (!mutable || draft.version !== entry.version || draft.status !== entry.status);
  const statusLabel = statusLabels[entry.status];
  const standardError = isCliErrorCode(entry.errorCode) && entry.errorCode !== "unknown" ? CLI_ERROR_TEXT[entry.errorCode] : undefined;
  const statusDetail = entry.status === "failed"
    ? (engine === "codex" && entry.errorCode === "read_only"
      ? userErrorText(entry.errorMessage, "Codex 未就绪，请检查终端")
      : entry.errorMessage
        ? userErrorText(entry.errorMessage, standardError ?? "发送失败")
        : standardError)
    : undefined;
  const terminal = entry.status === "sent" || entry.status === "confirmed" || entry.status === "withdrawn";
  const optimistic = entry.version === 0 && entry.status === "pending";
  const showMenu = (mutable || optimistic) && Boolean(onRetry || onEdit || onOpenInSide || onWithdraw);
  const showActions = !terminal && (mutable || optimistic || (withdrawable && Boolean(onWithdraw)));

  useEffect(() => {
    if (!menuOpen) return;
    const position = () => {
      const btn = moreBtn.current;
      if (!btn) return;
      const rect = btn.getBoundingClientRect();
      const menuHeight = menuRef.current?.offsetHeight || 136;
      const spaceBelow = window.innerHeight - rect.bottom - 12;
      const openUp = rect.top > menuHeight + 12 || spaceBelow < menuHeight;
      setMenuStyle({
        position: "fixed",
        right: Math.max(8, window.innerWidth - rect.right),
        ...(openUp ? { bottom: window.innerHeight - rect.top + 6 } : { top: rect.bottom + 6 }),
      });
    };
    position();
    const dismiss = (event: Event) => {
      const target = event.target as Node | null;
      if (!target) return;
      if (moreBtn.current?.contains(target) || menuRef.current?.contains(target)) return;
      setMenuOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        setMenuOpen(false);
        moreBtn.current?.focus({ preventScroll: true });
      }
    };
    const closeOnViewport = () => setMenuOpen(false);
    document.addEventListener("pointerdown", dismiss, true);
    document.addEventListener("keydown", onKey, true);
    window.addEventListener("resize", closeOnViewport);
    window.addEventListener("scroll", closeOnViewport, true);
    return () => {
      document.removeEventListener("pointerdown", dismiss, true);
      document.removeEventListener("keydown", onKey, true);
      window.removeEventListener("resize", closeOnViewport);
      window.removeEventListener("scroll", closeOnViewport, true);
    };
  }, [menuOpen]);

  useEffect(() => {
    if (!showMenu && menuOpen) setMenuOpen(false);
  }, [showMenu, menuOpen]);

  function closeEditor(returnFocus = false) {
    restoreFocus.current = returnFocus && !!rowRef.current?.contains(document.activeElement);
    setError("");
    setDraft(null);
  }

  async function run(action: () => Promise<unknown>, allowWithdraw = false) {
    const allowed = allowWithdraw ? withdrawable : mutable;
    if (busy || !allowed || stale) return;
    setBusy(true);
    setError("");
    try {
      await action();
      if (editing) closeEditor();
    } catch (cause) {
      if (cause instanceof CliApiError && cause.code === "conflict") setConflictVersion(entry.version);
      setError(cliErrorText(cause));
    } finally {
      setBusy(false);
    }
  }

  if (!editing && entry.status === "withdrawn") return null;

  const preview = queuePreviewText(entry.text, entry.pasteRanges);
  const draftText = draft ? composeDraftText(draft) : "";
  const failed = entry.status === "uncertain" || entry.status === "failed";

  return (
    <div className="na-queue-message" ref={rowRef} tabIndex={-1} data-status={entry.status} data-testid={entry.version === 0 ? "cli-user-echo" : undefined}>
      {draft ? (
        <form
          className="na-queue-editor"
          aria-label="编辑排队消息"
          aria-busy={busy}
          onSubmit={(event) => {
            event.preventDefault();
            if (onEdit && draftText) void run(() => onEdit(entry.id, draft.version, draftText));
          }}
          onKeyDown={(event) => {
            if (event.key === "Escape" && !event.nativeEvent.isComposing) {
              event.stopPropagation();
              event.preventDefault();
              if (!busy) closeEditor(true);
            } else if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              if (onEdit && draftText) void run(() => onEdit(entry.id, draft.version, draftText));
            }
          }}
        >
          <div className="na-queue-surface">
            <span aria-hidden="true">{draft.text}{"\u200b"}</span>
            <textarea
              ref={field}
              rows={1}
              aria-label="编辑排队消息"
              readOnly={busy || !!stale || !onEdit}
              value={draft.text}
              onChange={(event) => setDraft({ ...draft, text: event.target.value })}
            />
          </div>
          {draft.attachments.length > 0 ? (
            <div className="na-queue-attachments" aria-label="已附带文件">
              {draft.attachments.map((item) => (
                <span key={item.id} className="na-queue-attachment">
                  {item.kind === "image" && item.previewUrl ? (
                    <img src={item.previewUrl} alt="" />
                  ) : item.kind === "video" ? (
                    <Film size={12} strokeWidth={1.8} aria-hidden="true" />
                  ) : (
                    <Paperclip size={12} strokeWidth={1.8} aria-hidden="true" />
                  )}
                  <span>{item.name}</span>
                </span>
              ))}
            </div>
          ) : null}
          {stale ? (
            <div className="na-queue-note" role="status">
              {terminal || !["pending", "failed"].includes(entry.status) ? statusLabel : "消息已更新"}，草稿仍可复制
            </div>
          ) : null}
          <div className="na-queue-editor-actions">
            {!stale && onWithdraw ? (
              <Action className="na-queue-withdraw" icon={Trash2} label="撤销排队" disabled={busy}
                onClick={() => void run(() => onWithdraw(entry.id, draft.version))} />
            ) : null}
            <Action icon={X} label={stale ? "关闭" : "取消修改"} disabled={busy} onClick={() => closeEditor()} />
            <Action icon={Check} className="na-queue-save" type="submit" label="保存修改"
              disabled={busy || !!stale || !onEdit || !draftText} />
          </div>
        </form>
      ) : (
        <div className="na-queue-row" aria-busy={busy}>
          <span className="na-queue-row-icon"><QueueIcon size={15} /></span>
          <span className="na-queue-row-text" title={preview}>{preview}</span>
          {failed ? (
            <output className="na-queue-status" data-warning="1" title={statusDetail}>
              {statusDetail ?? statusLabel}
            </output>
          ) : null}
          {showActions ? (
            <div className="na-queue-row-actions" data-pending={optimistic ? "1" : undefined}>
              {entry.status === "failed" && onRetry ? (
                <button
                  type="button"
                  className="na-queue-retry"
                  disabled={busy || !mutable || !online}
                  title="重试发送"
                  aria-label="重试发送"
                  onClick={() => void run(() => onRetry(entry.id, entry.version, entry.text))}
                >
                  <RotateCcw size={13.5} strokeWidth={1.85} aria-hidden="true" />
                  <span>重试</span>
                </button>
              ) : null}
              {entry.status === "pending" && steerLabel && onSteer ? (
                <button
                  type="button"
                  className="na-queue-steer"
                  disabled={busy || !mutable}
                  title={steerLabel}
                  aria-label={steerLabel}
                  onClick={() => void run(() => onSteer(entry.id, entry.version))}
                >
                  <CornerDownRight size={13.5} strokeWidth={1.85} aria-hidden="true" />
                  <span>{steerLabel}</span>
                </button>
              ) : null}
              {onWithdraw ? (
                <button
                  type="button"
                  className="na-queue-icon-btn"
                  disabled={busy || !withdrawable}
                  title="撤销排队"
                  aria-label="撤销排队"
                  onClick={() => void run(() => onWithdraw(entry.id, entry.version), true)}
                >
                  <Trash2 size={15} strokeWidth={1.75} aria-hidden="true" />
                </button>
              ) : null}
              {showMenu ? (
                <button
                  ref={moreBtn}
                  type="button"
                  className="na-queue-more-btn"
                  data-open={menuOpen ? "1" : undefined}
                  disabled={busy || !mutable}
                  title="更多操作"
                  aria-label="更多操作"
                  aria-haspopup="menu"
                  aria-expanded={menuOpen}
                  onClick={() => setMenuOpen((open) => !open)}
                >
                  <MoreHorizontal size={15} strokeWidth={1.9} aria-hidden="true" />
                </button>
              ) : null}
            </div>
          ) : null}
        </div>
      )}
      {error ? <div className="na-queue-note" role="alert">{error}</div> : null}
      {menuOpen && showMenu && createPortal(
        <div
          ref={menuRef}
          className="na-queue-menu"
          role="menu"
          aria-label="排队消息操作"
          style={menuStyle}
        >
          {entry.status === "failed" && onRetry ? (
            <button
              type="button"
              role="menuitem"
              disabled={!online}
              onClick={() => {
                setMenuOpen(false);
                void run(() => onRetry(entry.id, entry.version, entry.text));
              }}
            >
              <RotateCcw size={14.5} strokeWidth={1.8} aria-hidden="true" />
              <span>重试发送</span>
            </button>
          ) : null}
          {onEdit ? (
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setMenuOpen(false);
                setError("");
                const extracted = extractRestoredAttachments(entry.text);
                const text = extracted.attachments.length > 0 ? extracted.body : entry.text;
                setDraft({
                  text,
                  raw: entry.text,
                  initialText: text,
                  attachments: extracted.attachments,
                  version: entry.version,
                  status: entry.status,
                });
              }}
            >
              <Pencil size={14.5} strokeWidth={1.8} aria-hidden="true" />
              <span>编辑消息</span>
            </button>
          ) : null}
          {onOpenInSide ? (
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setMenuOpen(false);
                void run(() => onOpenInSide(entry));
              }}
            >
              <MessageCirclePlus size={14.5} strokeWidth={1.8} aria-hidden="true" />
              <span>在侧边聊天中打开</span>
            </button>
          ) : null}
          {onWithdraw ? (
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setMenuOpen(false);
                void run(() => onWithdraw(entry.id, entry.version));
              }}
            >
              <QueueIcon size={14.5} />
              <span>关闭排队</span>
            </button>
          ) : null}
        </div>,
        document.body,
      )}
    </div>
  );
}
