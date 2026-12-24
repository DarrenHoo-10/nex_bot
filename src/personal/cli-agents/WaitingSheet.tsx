// Lazy-loaded mobile "等你处理" bottom sheet shared across WaitingTray,
// mobile TaskBoard waiting rows, and Android notification taps.
// Reuses RequestCard for Agent requests and existing /api/approvals rules for Bot approvals.
import { useEffect, useMemo, useRef, useState } from "react";
import type { CliAnswerDecision, CliSessionKey } from "../../../shared/cli-agents";
import { api, str, type RecordRow } from "../api";
import { userErrorText } from "../../lib/http-errors";
import { addBackStep } from "../android-back";
import { useModalFocus } from "../ui/modal-layer";
import { AgentAvatar } from "../components/AgentAvatar";
import { PlushTabMark } from "../components/WorkspaceTabs";
import { answerRequest, CliApiError } from "./api";
import { PermissionDetailBody, RequestCard, useSheetSwipeDown } from "./RequestCard";
import type { RequestRecord } from "./requests";
import {
  formatWaitingRemainingLabel,
  GUIDANCE_UNCERTAIN_TEXT,
  isGuidanceUncertainError,
  parsePermissionDetail,
  type BotWaitingEntry,
  type WaitingQueueItem,
} from "./waiting-queue";

const DOUBLE_TAP_LOCK_MS = 500;

export interface WaitingSheetProps {
  open: boolean;
  dark: boolean;
  item: WaitingQueueItem | null;
  resolvedElsewhere: WaitingQueueItem | null;
  guidanceFailedItem: WaitingQueueItem | null;
  totalCount: number;
  truncated: boolean;
  snapshotLoading: boolean;
  snapshotFailed: boolean;
  bots: readonly RecordRow[];
  onClose(): void;
  onSnooze(item: WaitingQueueItem): void;
  onResolvedLocally(item: WaitingQueueItem): void;
  onBeginGuidance(itemId: string): void;
  onFailGuidance(item: WaitingQueueItem): void;
  onUncertainGuidance(item: WaitingQueueItem): boolean;
  onEndGuidance(itemId: string): void;
  onOpenCliSession(key: CliSessionKey): void;
  onOpenBot(botId: string, focusComposer?: boolean): void;
  onReloadBotState(): Promise<unknown>;
}

function formatBotApprovalArguments(approval: RecordRow): string {
  const raw = str((approval as Record<string, unknown>).display_arguments_json as string | undefined) || str(approval.arguments_json);
  if (!raw.trim()) return "";
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (approval.tool_name === "memory.forget") {
      try {
        const snapshot = JSON.parse(str(approval.authorization_snapshot_json)) as Record<string, unknown>;
        return JSON.stringify({ ...parsed, 清理范围: snapshot.forgetCounts }, null, 2);
      } catch { /* keep parsed */ }
    }
    return JSON.stringify(parsed, null, 2);
  } catch {
    return raw;
  }
}

function BotApprovalSheet({
  item,
  bots,
  remainingLabel,
  locked,
  onClose,
  onSnooze,
  onResolvedLocally,
  onOpenBot,
  onReloadBotState,
}: {
  item: BotWaitingEntry;
  bots: readonly RecordRow[];
  remainingLabel: string;
  locked: boolean;
  onClose(): void;
  onSnooze(): void;
  onResolvedLocally(): void;
  onOpenBot(botId: string, focusComposer?: boolean): void;
  onReloadBotState(): Promise<unknown>;
}) {
  const [busy, setBusy] = useState<"allow" | "deny" | "remember" | "discuss" | null>(null);
  const [error, setError] = useState("");
  const cardRef = useRef<HTMLElement>(null);
  const swipe = useSheetSwipeDown(onClose);
  useModalFocus(true, cardRef);

  useEffect(() => {
    setError("");
    setBusy(null);
  }, [item.id]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing) {
        event.preventDefault();
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  useEffect(() => addBackStep(() => { onClose(); return true; }), [onClose]);

  const parsedArgs = useMemo(() => {
    const raw = formatBotApprovalArguments(item.approval);
    if (!raw.trim()) return null;
    return parsePermissionDetail(str(item.approval.tool_name), "", raw);
  }, [item.approval]);
  const reviewReason = str(item.approval.review_reason).trim();

  const submit = async (kind: "allow" | "deny" | "remember" | "discuss") => {
    if (busy || locked) return;
    setBusy(kind);
    setError("");
    try {
      const payload =
        kind === "discuss"
          ? { id: item.approval.id, hash: item.approval.argument_hash, allow: false, action: "discuss" }
          : kind === "deny"
            ? { id: item.approval.id, hash: item.approval.argument_hash, allow: false }
            : kind === "remember"
              ? { id: item.approval.id, hash: item.approval.argument_hash, allow: true, remember: true }
              : { id: item.approval.id, hash: item.approval.argument_hash, allow: true };
      await api("approvals", payload);
      onResolvedLocally();
      void onReloadBotState();
      if (kind === "discuss") {
        onClose();
        onOpenBot(item.botId, true);
      }
    } catch (cause) {
      setError(userErrorText(cause, "提交失败，请重试"));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div
      className="na-request-modal-overlay"
      data-full-viewport="1"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <article
        ref={cardRef}
        tabIndex={-1}
        className={`cli-request na-island is-permission is-modal na-ask is-mobile-sheet${locked ? " is-locked" : ""}`}
        data-state="pending"
        role="dialog"
        aria-modal="true"
        aria-label={`${item.title} 的审批请求`}
        style={swipe.sheetStyle}
      >
        <div className="na-sheet-drag" {...swipe.dragHandlers}>
          <span className="na-request-grabber" aria-hidden="true" />
          <div className="na-sheet-who">
            <span className="na-sheet-avatar" aria-hidden="true">
              <AgentAvatar bot={item.bot} allBots={bots as RecordRow[]} size={34} showBadge={false} />
            </span>
            <div className="na-sheet-who-copy">
              <strong>{item.title}</strong>
              {item.meta ? <small>{item.meta}</small> : null}
            </div>
            {remainingLabel ? <em className="na-sheet-more">{remainingLabel}</em> : null}
          </div>
        </div>

        <h2 className="na-sheet-title">{item.sheetTitle}</h2>

        <div className="na-sheet-body">
          {parsedArgs ? <PermissionDetailBody parsed={parsedArgs} resetKey={item.id} /> : null}
          {reviewReason ? <small className="na-sheet-note">转人工：{reviewReason}</small> : null}
          {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
        </div>

        <div className="na-sheet-two">
          <button
            type="button"
            className="na-sheet-act is-no"
            disabled={!!busy || locked}
            onClick={() => void submit("deny")}
          >
            {busy === "deny" ? "拒绝中…" : "拒绝"}
          </button>
          <button
            type="button"
            className="na-sheet-act is-yes"
            disabled={!!busy || locked}
            onClick={() => void submit("allow")}
          >
            {busy === "allow" ? "允许中…" : "允许一次"}
          </button>
        </div>

        <div className="na-sheet-links">
          <button type="button" disabled={!!busy} onClick={onSnooze}>稍后</button>
          <button type="button" onClick={() => { onClose(); onOpenBot(item.botId); }}>打开对话</button>
          <button type="button" disabled={!!busy || locked} onClick={() => void submit("discuss")}>先聊两句</button>
          {!item.rememberDisabled ? (
            <button type="button" disabled={!!busy || locked} onClick={() => void submit("remember")}>
              {busy === "remember" ? "处理中…" : "始终允许"}
            </button>
          ) : null}
        </div>
      </article>
    </div>
  );
}

function StatusFallbackSheet({
  item,
  bots,
  remainingLabel,
  mode,
  onClose,
  onSnooze,
  onOpenTarget,
}: {
  item: WaitingQueueItem;
  bots: readonly RecordRow[];
  remainingLabel: string;
  mode: "loading" | "unavailable" | "resolved-elsewhere" | "guidance-failed";
  onClose(): void;
  onSnooze(): void;
  onOpenTarget(): void;
}) {
  const cardRef = useRef<HTMLElement>(null);
  const swipe = useSheetSwipeDown(onClose);
  useModalFocus(true, cardRef);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing) {
        event.preventDefault();
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  useEffect(() => addBackStep(() => { onClose(); return true; }), [onClose]);

  const openLabel = item.side === "bot" ? "打开对话" : "打开会话";

  return (
    <div
      className="na-request-modal-overlay"
      data-full-viewport="1"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <article
        ref={cardRef}
        tabIndex={-1}
        className="cli-request na-island is-modal na-ask is-mobile-sheet"
        data-state="pending"
        role="dialog"
        aria-modal="true"
        aria-label="等你处理"
        style={swipe.sheetStyle}
      >
        <div className="na-sheet-drag" {...swipe.dragHandlers}>
          <span className="na-request-grabber" aria-hidden="true" />
          <div className="na-sheet-who">
            <span className="na-sheet-avatar" aria-hidden="true">
              {item.side === "agent" ? (
                <PlushTabMark variant="agent" size={34} />
              ) : (
                <AgentAvatar bot={item.bot} allBots={bots as RecordRow[]} size={34} showBadge={false} />
              )}
            </span>
            <div className="na-sheet-who-copy">
              <strong>{item.title}</strong>
              {item.meta ? <small>{item.meta}</small> : null}
            </div>
            {remainingLabel ? <em className="na-sheet-more">{remainingLabel}</em> : null}
          </div>
        </div>

        <h2 className="na-sheet-title">{item.sheetTitle}</h2>

        <div className="na-sheet-body">
          {mode === "loading" ? (
            <div className="na-sheet-status-box" role="status">正在读取完整内容…</div>
          ) : mode === "resolved-elsewhere" ? (
            <div className="na-sheet-status-box is-resolved" role="status">已在其他设备处理</div>
          ) : mode === "guidance-failed" ? (
            <div className="na-sheet-status-box is-error" role="alert">{GUIDANCE_UNCERTAIN_TEXT}</div>
          ) : (
            <div className="na-sheet-status-box" role="status">暂时无法读取完整内容</div>
          )}
        </div>

        {mode === "loading" ? (
          <>
            <div className="na-sheet-two">
              <button type="button" className="na-sheet-act is-no" disabled>拒绝</button>
              <button type="button" className="na-sheet-act is-yes" disabled>允许一次</button>
            </div>
            <div className="na-sheet-links">
              <button type="button" onClick={onSnooze}>稍后</button>
              <button type="button" onClick={onOpenTarget}>{openLabel}</button>
            </div>
          </>
        ) : mode === "guidance-failed" ? (
          <div className="na-sheet-single">
            <button type="button" className="na-sheet-act is-yes" onClick={onOpenTarget}>{openLabel}</button>
          </div>
        ) : mode === "unavailable" ? (
          <div className="na-sheet-links">
            <button type="button" onClick={onOpenTarget}>{openLabel}</button>
          </div>
        ) : null}
      </article>
    </div>
  );
}

export default function WaitingSheet({
  open,
  dark,
  item,
  resolvedElsewhere,
  guidanceFailedItem,
  totalCount,
  truncated,
  snapshotLoading,
  snapshotFailed,
  bots,
  onClose,
  onSnooze,
  onResolvedLocally,
  onBeginGuidance,
  onFailGuidance,
  onUncertainGuidance,
  onEndGuidance,
  onOpenCliSession,
  onOpenBot,
  onReloadBotState,
}: WaitingSheetProps) {
  const [locked, setLocked] = useState(false);
  const activeId = guidanceFailedItem?.id ?? resolvedElsewhere?.id ?? item?.id ?? null;

  // Lock action buttons for 500ms whenever new content appears so a double tap cannot approve the next item.
  useEffect(() => {
    if (!open || !activeId) {
      setLocked(false);
      return;
    }
    setLocked(true);
    const timer = window.setTimeout(() => setLocked(false), DOUBLE_TAP_LOCK_MS);
    return () => window.clearTimeout(timer);
  }, [open, activeId]);

  const record = useMemo<RequestRecord | null>(() => {
    if (!item || item.side !== "agent" || !item.request) return null;
    return { view: item.request, closed: false };
  }, [item]);

  if (!open) return null;

  const shown = guidanceFailedItem ?? resolvedElsewhere ?? item;
  if (!shown) return null;

  const remainingLabel = formatWaitingRemainingLabel(totalCount, truncated);

  let content: React.ReactNode;
  if (guidanceFailedItem) {
    content = (
      <StatusFallbackSheet
        item={guidanceFailedItem}
        bots={bots}
        remainingLabel={remainingLabel}
        mode="guidance-failed"
        onClose={onClose}
        onSnooze={() => onSnooze(guidanceFailedItem)}
        onOpenTarget={() => {
          onClose();
          if (guidanceFailedItem.side === "bot") onOpenBot(guidanceFailedItem.botId);
          else onOpenCliSession(guidanceFailedItem.sessionKey);
        }}
      />
    );
  } else if (resolvedElsewhere) {
    content = (
      <StatusFallbackSheet
        item={resolvedElsewhere}
        bots={bots}
        remainingLabel={remainingLabel}
        mode="resolved-elsewhere"
        onClose={onClose}
        onSnooze={() => onSnooze(resolvedElsewhere)}
        onOpenTarget={() => {
          onClose();
          if (resolvedElsewhere.side === "bot") onOpenBot(resolvedElsewhere.botId);
          else onOpenCliSession(resolvedElsewhere.sessionKey);
        }}
      />
    );
  } else if (shown.side === "bot") {
    content = (
      <BotApprovalSheet
        item={shown}
        bots={bots}
        remainingLabel={remainingLabel}
        locked={locked}
        onClose={onClose}
        onSnooze={() => onSnooze(shown)}
        onResolvedLocally={() => onResolvedLocally(shown)}
        onOpenBot={onOpenBot}
        onReloadBotState={onReloadBotState}
      />
    );
  } else if (record) {
    content = (
      <RequestCard
        key={record.view.id}
        record={record}
        now={Date.now()}
        onAnswer={async (id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean) => {
          const isGuidance = decision === "discuss" || decision === "skip";
          if (isGuidance) onBeginGuidance(shown.id);
          try {
            const res = await answerRequest(id, decision, answers, always);
            if (isGuidance && res.outcome === "unknown") {
              onFailGuidance(shown);
              return res;
            }
            if (isGuidance) onEndGuidance(shown.id);
            onResolvedLocally(shown);
            if (decision === "discuss") {
              onClose();
              onOpenCliSession(shown.sessionKey);
            }
            return res;
          } catch (cause) {
            if (isGuidance && cause instanceof CliApiError && cause.code === "unknown") {
              onFailGuidance(shown);
              return { outcome: "unknown" };
            }
            if (isGuidance && isGuidanceUncertainError(cause)) {
              if (onUncertainGuidance(shown)) {
                return { outcome: "unknown" };
              }
              throw cause;
            }
            if (isGuidance) onEndGuidance(shown.id);
            throw cause;
          }
        }}
        sheetContext={{
          who: shown.title,
          meta: shown.meta,
          remainingLabel,
          heading: shown.sheetTitle,
          locked,
          fullViewport: true,
          onClose,
          onSnooze: () => onSnooze(shown),
          onOpenSession: () => {
            onClose();
            onOpenCliSession(shown.sessionKey);
          },
        }}
      />
    );
  } else {
    content = (
      <StatusFallbackSheet
        item={shown}
        bots={bots}
        remainingLabel={remainingLabel}
        mode={snapshotLoading && !snapshotFailed ? "loading" : "unavailable"}
        onClose={onClose}
        onSnooze={() => onSnooze(shown)}
        onOpenTarget={() => {
          onClose();
          onOpenCliSession(shown.sessionKey);
        }}
      />
    );
  }

  return (
    <div className="na-stage waiting-sheet-stage" data-dark={dark ? "1" : "0"}>
      <div className="cli-app waiting-sheet-app" data-dark={dark ? "1" : "0"}>
        {content}
      </div>
    </div>
  );
}
