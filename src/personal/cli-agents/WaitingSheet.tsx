import { approvalButton } from "../ui/overlay";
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
import { answerRequest } from "./api";
import { PermissionDetailBody, RequestCard, useSheetSwipeDown } from "./RequestCard";
import { submitErrorResult, submitSheetAnswer, uncertainText, useSheetLock, type SubmitResult, type WaitingQueueController } from "./use-waiting-queue";
import {
  formatWaitingRemainingLabel,
  parsePermissionDetail,
  type BotWaitingEntry,
  type WaitingQueueItem,
} from "./waiting-queue";

export interface WaitingSheetProps {
  queue: WaitingQueueController;
  dark: boolean;
  bots: readonly RecordRow[];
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
  onBegin,
  onFinish,
  onOpenBot,
  onReloadBotState,
}: {
  item: BotWaitingEntry;
  bots: readonly RecordRow[];
  remainingLabel: string;
  locked: boolean;
  onClose(): void;
  onSnooze(): void;
  onBegin(guidance: boolean): boolean;
  onFinish(result: SubmitResult, discuss?: boolean): boolean;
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
    return parsePermissionDetail(str(item.approval.tool_name), "", raw, "bot");
  }, [item.approval]);
  const reviewReason = str(item.approval.review_reason).trim();

  const submit = async (kind: "allow" | "deny" | "remember" | "discuss") => {
    if (busy || locked || !onBegin(kind === "discuss")) return;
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
      if (!onFinish("submitOk", kind === "discuss")) return;
      void onReloadBotState().catch(() => { /* keep the confirmed result until the next sync */ });
      if (kind === "discuss") {
        onOpenBot(item.botId, true);
      }
    } catch (cause) {
      const result = submitErrorResult(cause, true);
      if (!onFinish(result)) return;
      if (result === "submitGone" || result === "submitUncertain") {
        void onReloadBotState().catch(() => { /* keep the confirmed result until the next sync */ });
        return;
      }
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
            {...approvalButton(!!busy || locked)}
            onClick={() => void submit("deny")}
          >
            {busy === "deny" ? "拒绝中…" : "拒绝"}
          </button>
          <button
            type="button"
            className="na-sheet-act is-yes"
            {...approvalButton(!!busy || locked)}
            onClick={() => void submit("allow")}
          >
            {busy === "allow" ? "允许中…" : "允许一次"}
          </button>
        </div>

        <div className="na-sheet-links">
          <button type="button" {...approvalButton(!!busy)} onClick={onSnooze}>稍后</button>
          <button type="button" onClick={() => { onClose(); onOpenBot(item.botId); }}>打开对话</button>
          <button type="button" {...approvalButton(!!busy || locked)} onClick={() => void submit("discuss")}>先聊两句</button>
          {!item.rememberDisabled ? (
            <button type="button" {...approvalButton(!!busy || locked)} onClick={() => void submit("remember")}>
              {busy === "remember" ? "处理中…" : "始终允许"}
            </button>
          ) : null}
        </div>
      </article>
    </div>
  );
}

function isWaitingItemExpired(item: WaitingQueueItem, now: number): boolean {
  const expiry = item.side === "bot" ? Number(item.approval.expires_at) : item.request?.expiresAt;
  return typeof expiry === "number" && Number.isFinite(expiry) && expiry > 0 && expiry <= now;
}

function StatusFallbackSheet({
  item,
  bots,
  remainingLabel,
  mode,
  onClose,
  onSnooze,
  onOpenTarget,
  onRetry,
  message,
}: {
  item: WaitingQueueItem;
  bots: readonly RecordRow[];
  remainingLabel: string;
  mode: "gone" | "loading" | "unavailable" | "resolved-elsewhere" | "guidance-failed";
  onClose(): void;
  onSnooze(): void;
  onOpenTarget(): void;
  onRetry(): void;
  message: string;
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
          ) : mode === "gone" ? (
            <div className="na-sheet-status-box" role="status">这件已经处理或过期了</div>
          ) : mode === "resolved-elsewhere" ? (
            <div className="na-sheet-status-box is-resolved" role="status">
              {isWaitingItemExpired(item, Date.now()) ? "请求已过期" : "已在其他设备处理"}
            </div>
          ) : mode === "guidance-failed" ? (
            <div className="na-sheet-status-box is-error" role="alert">{message}</div>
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
        ) : mode === "unavailable" || mode === "gone" ? (
          <div className="na-sheet-links">
            {mode === "unavailable" && <button type="button" onClick={onRetry}>重试</button>}
            <button type="button" onClick={onOpenTarget}>{openLabel}</button>
          </div>
        ) : null}
      </article>
    </div>
  );
}

export default function WaitingSheet({
  queue, dark, bots, onOpenCliSession, onOpenBot, onReloadBotState,
}: WaitingSheetProps) {
  const { sheet, sheetItem: item, closeSheet: onClose } = queue;
  const locked = useSheetLock(sheet, !queue.retryWaiting);
  if (!sheet.open || !item) return null;
  const { token, status } = sheet;
  const remainingLabel = formatWaitingRemainingLabel(queue.items.length, queue.truncated);
  const onSnooze = () => queue.snoozeItem(item);
  const onOpenTarget = () => {
    onClose();
    if (item.side === "bot") onOpenBot(item.botId);
    else onOpenCliSession(item.sessionKey);
  };
  const onBegin = (guidance: boolean) => !locked && queue.beginSubmit(token, guidance);
  const onFinish = (result: SubmitResult, discuss?: boolean) => queue.finishSubmit(token, result, discuss);
  let content: React.ReactNode;
  if (status !== "ready" && status !== "submitting") {
    const mode = status === "uncertain" ? "guidance-failed"
      : status === "elsewhere" ? "resolved-elsewhere"
      : status === "loading" && queue.snapshotFailed ? "unavailable" : status;
    content = (
      <StatusFallbackSheet
        key={token} item={item} bots={bots} remainingLabel={remainingLabel} mode={mode} message={uncertainText(sheet)}
        onClose={onClose} onSnooze={onSnooze} onOpenTarget={onOpenTarget} onRetry={queue.retryContent}
      />
    );
  } else if (item.side === "bot") {
    content = (
      <BotApprovalSheet
        key={token} item={item} bots={bots} remainingLabel={remainingLabel} locked={locked}
        onClose={onClose} onSnooze={onSnooze} onBegin={onBegin} onFinish={onFinish}
        onOpenBot={onOpenBot} onReloadBotState={onReloadBotState}
      />
    );
  } else if (item.request) {
    content = (
      <RequestCard
        key={token}
        record={{ view: item.request, closed: false }}
        now={Date.now()}
        onAnswer={async (id: string, decision: CliAnswerDecision, answers?: Record<string, string>) => {
          const discuss = decision === "discuss";
          if (id !== item.request?.id || !onBegin(discuss || decision === "skip")) return;
          const success = await submitSheetAnswer(
            () => answerRequest(id, decision, answers),
            result => onFinish(result, discuss),
          );
          if (success && discuss) onOpenCliSession(item.sessionKey);
        }}
        sheetContext={{
          retryWaiting: queue.retryWaiting,
          who: item.title, meta: item.meta, remainingLabel, heading: item.sheetTitle,
          locked, fullViewport: true, onClose, onSnooze, onOpenSession: onOpenTarget,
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
