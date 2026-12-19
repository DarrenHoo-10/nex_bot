import { publicTaskFailure } from "../../../shared/public-errors";
// Activity overview ("动态") pane: waiting items, Bot dispatches and collaboration runs.
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  Activity,
  ArrowLeft,
  Ban,
  Check,
  ChevronRight,
  Circle,
  CircleCheck,
  CircleSlash,
  CircleX,
  Clock3,
  Eye,
  Loader,
  PanelRight,
  RefreshCw,
  X,
} from "lucide-react";
import type { CliAnswerDecision, CliSessionKey, CliSessionView, ServerMessage } from "../../../shared/cli-agents";
import type {
  CliBoard,
  CliBoardDispatch,
  CliBoardRun,
  CliBoardTask,
  CliBoardTaskStatus,
  CliBoardWaitingItem,
} from "../../../shared/cli-board";
import { dispatchCheckLine } from "../../../shared/cli-dispatch";
import { ConfirmDialog } from "../ui/Dialog";
import { buildTeamReportBrief } from "./team";
import { acceptDispatch, answerRequest, cancelDispatch, CliApiError, cliErrorText, fetchBoard } from "./api";
import {
  BOARD_DISPATCH_STATUS_LABEL,
  BOARD_TASK_STATUS_LABEL,
  dispatchByTeamRun,
  formatRelativeTime,
  formatWaitingDependencies,
  groupBoardRuns,
  isBoardRunOpen,
  isDispatchOpen,
  readWaitingSnoozes,
  runActivity,
  snoozeWaitingItem,
  splitBoard,
  visibleWaitingItems,
  waitingKindLabel,
  waitingSnoozeStorageKey,
  writeWaitingSnoozes,
  type WaitingSnoozeMap,
} from "./board";
import { sessionTitle } from "./session-model";
import type { CliStream } from "./stream";
import { usePhoneWidth } from "./use-phone-width";
import "./task-board.css";

const STREAM_DEBOUNCE_MS = 500;
const STREAM_THROTTLE_MS = 1_500;
const REFRESH_INTERVAL_MS = 15_000;
function boardAttentionSignature(board: CliBoard): string {
  const parts: string[] = [];
  for (const d of board.dispatches) {
    if (!isDispatchOpen(d.status)) continue;
    parts.push(`d:${d.sessionKey}:${d.id}:${d.status}:${d.reworkCount}:${d.question ?? ""}`);
  }
  const waitingNeedsYou = new Set<CliSessionKey>();
  for (const w of board.waiting ?? []) {
    if (w.kind === "request") {
      if (!waitingNeedsYou.has(w.sessionKey)) {
        waitingNeedsYou.add(w.sessionKey);
        parts.push(`w:${w.sessionKey}:needs_you`);
      }
    } else if (w.kind === "error") {
      parts.push(`w:${w.sessionKey}:error:${w.since}`);
    }
  }
  parts.sort();
  return parts.join("|");
}

function attentionSignature(message: ServerMessage): string | null {
  if (message.type !== "attention") return null;
  const parts: string[] = [];
  for (const view of message.sessions) {
    if (view.dispatch) {
      const d = view.dispatch;
      parts.push(`d:${view.key}:${d.id}:${d.status}:${d.reworkCount}:${d.question ?? ""}`);
    }
    if (view.phase === "needs_you") {
      parts.push(`w:${view.key}:needs_you`);
    } else if (view.phase === "error") {
      parts.push(`w:${view.key}:error:${view.since}`);
    }
  }
  parts.sort();
  return parts.join("|");
}

function waitingAnswerErrorText(cause: unknown): string {
  if (cause instanceof CliApiError && cause.code === "not_found") return "请求已处理或已过期";
  return cliErrorText(cause);
}

export interface TaskBoardProps {
  /** Preserve the mobile return position without background polling or stream listeners. */
  suspended?: boolean;
  permissionDetail?(key: CliSessionKey, id: string): string | undefined;
  stream: CliStream;
  sessions: CliSessionView[];
  titleOf(key: CliSessionKey): string;
  onSelect(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
  onBack?(): void;
  settings?: ReactNode;
  paused?: boolean;
  pauseBusy?: boolean;
  onTogglePause?(paused: boolean): void | Promise<void>;
  /** Account/workspace scope for per-account snooze storage (`nexbot.cliBoardSnooze:<coreId>`). */
  storageScope?: string;
  /** Shared request-answer callback (syncs workspace request store when provided). */
  onAnswerRequest?(key: CliSessionKey, id: string, decision: CliAnswerDecision, answers?: Record<string, string>): Promise<unknown>;
}

type BoardTab = "active" | "ended";

function TaskStatusIcon({ status }: { status: CliBoardTaskStatus }) {
  const label = BOARD_TASK_STATUS_LABEL[status];
  let icon: ReactNode;
  switch (status) {
    case "waiting":
      icon = <Clock3 size={14} aria-hidden="true" />;
      break;
    case "ready":
      icon = <Circle size={14} aria-hidden="true" />;
      break;
    case "running":
      icon = <Loader size={14} aria-hidden="true" />;
      break;
    case "succeeded":
      icon = <CircleCheck size={14} aria-hidden="true" />;
      break;
    case "failed":
      icon = <CircleX size={14} aria-hidden="true" />;
      break;
    case "blocked":
      icon = <Ban size={14} aria-hidden="true" />;
      break;
    case "cancelled":
      icon = <CircleSlash size={14} aria-hidden="true" />;
      break;
  }
  return (
    <span className="tb-task-icon" data-status={status} role="img" aria-label={label} title={label}>
      {icon}
    </span>
  );
}

function SessionActionButtons({
  sessionKey,
  onSelect,
  onPeek,
  onPin,
}: {
  sessionKey: CliSessionKey;
  onSelect?(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  if (!onSelect && !onPeek && !onPin) return null;
  return (
    <span className="tb-hover-actions">
      {onSelect ? (
        <button type="button" className="tb-waiting-btn" onClick={() => onSelect(sessionKey)}>打开会话</button>
      ) : null}
      {onPeek ? (
        <button
          type="button"
          className="tb-action-btn"
          aria-label="速览"
          title="速览"
          onClick={(event) => onPeek(sessionKey, event.currentTarget)}
        >
          <Eye size={14} aria-hidden="true" />
        </button>
      ) : null}
      {onPin ? (
        <button
          type="button"
          className="tb-action-btn"
          aria-label="在右侧打开"
          title="在右侧打开"
          onClick={() => onPin(sessionKey)}
        >
          <PanelRight size={14} aria-hidden="true" />
        </button>
      ) : null}
    </span>
  );
}

function waitingPrompt(item: CliBoardWaitingItem, narrow: boolean) {
  if (item.kind === "error") return publicTaskFailure(item.text);
  return narrow && item.requestKind === "question" && item.question ? item.question : item.text;
}

function WaitingRow({
  item,
  narrow,
  detail,
  sessionName,
  relativeTime,
  expanded,
  busyAction,
  errorText,
  onToggleExpand,
  onSelect,
  onPeek,
  onPin,
  onAnswer,
  onSnooze,
}: {
  item: CliBoardWaitingItem;
  narrow: boolean;
  detail?: string;
  sessionName: string;
  relativeTime: string;
  expanded: boolean;
  busyAction?: string;
  errorText?: string;
  onToggleExpand(id: string): void;
  onSelect(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
  onAnswer(item: CliBoardWaitingItem, decision: CliAnswerDecision, answers?: Record<string, string>, busyKey?: string): void;
  onSnooze(item: CliBoardWaitingItem): void;
}) {
  const kindLabel = waitingKindLabel(item);
  const busy = Boolean(busyAction);
  const isPermission = item.kind === "request" && item.requestKind === "permission" && Boolean(item.requestId);
  const isSingleChoice = item.kind === "request"
    && item.requestKind === "question"
    && Boolean(item.requestId)
    && item.singleChoice === true
    && Boolean(item.question)
    && Boolean(item.options?.length);
  const isSecret = item.kind === "request" && (item.requestKind === "secret-fill" || item.requestKind === "secret-reveal");
  const dotStatus = item.kind === "error" ? "error" : "needs_user";
  const inline = (isPermission && !!detail) || isSingleChoice;
  const prompt = waitingPrompt(item, narrow);

  return (
    <div className="tb-dispatch-item tb-waiting-item" data-kind={item.kind} data-expanded={expanded ? "1" : undefined}>
      <div className="tb-dispatch-row tb-waiting-row">
        <button
          type="button"
          className="tb-row-main"
          aria-expanded={narrow ? expanded : undefined}
          onClick={() => narrow ? onToggleExpand(item.id) : onSelect(item.sessionKey)}
        >
          <span
            className="tb-dot"
            data-status={dotStatus}
            role="img"
            aria-label={kindLabel}
            title={kindLabel}
          />
          <span className="tb-dispatch-body">
            <span className="tb-waiting-head">
              <span className="tb-dispatch-title" title={sessionName}>{sessionName}</span>
              <span className="tb-run-status tb-waiting-tag" data-kind={item.kind}>{kindLabel}</span>
              {relativeTime ? <span className="tb-meta-time">{relativeTime}</span> : null}
            </span>
            <span className="tb-waiting-text" data-expanded={expanded ? "1" : undefined} title={prompt}>
              {prompt}
            </span>
          </span>
          {narrow && <ChevronRight className="tb-chevron" size={16} aria-hidden="true" />}
        </button>
        {!narrow && <div className="tb-row-actions">
          <SessionActionButtons sessionKey={item.sessionKey} onPeek={onPeek} onPin={onPin} />
          <button
            type="button"
            className="tb-expand-btn"
            aria-expanded={expanded}
            aria-label={expanded ? "收起内容" : "展开内容"}
            title={expanded ? "收起内容" : "展开内容"}
            onClick={() => onToggleExpand(item.id)}
          >
            <ChevronRight size={14} aria-hidden="true" />
          </button>
        </div>}
      </div>
      {expanded && isPermission && detail && <pre className="tb-approval-detail">{detail}</pre>}
      {(!narrow || expanded) && <div className="tb-waiting-actions" data-inline={narrow && inline ? "1" : undefined}>
        {isPermission && detail && !expanded ? (
          <button type="button" className="tb-waiting-btn" onClick={() => onToggleExpand(item.id)}>查看详情</button>
        ) : isPermission && detail ? (
          <>
            <button
              type="button"
              className="tb-waiting-btn"
              data-tone="primary"
              disabled={busy}
              onClick={() => onAnswer(item, "allow", undefined, "allow")}
            >
              {busyAction === "allow" ? "允许中…" : narrow ? "允许一次" : "允许"}
            </button>
            <button
              type="button"
              className="tb-waiting-btn"
              data-tone="danger"
              disabled={busy}
              onClick={() => onAnswer(item, "deny", undefined, "deny")}
            >
              {busyAction === "deny" ? "拒绝中…" : "拒绝"}
            </button>
          </>
        ) : isSingleChoice ? (
          item.options!.map((option) => (
            <button
              key={option}
              type="button"
              className="tb-waiting-btn"
              disabled={busy}
              title={option}
              onClick={() => onAnswer(item, "allow", { [item.question!]: option }, option)}
            >
              {busyAction === option ? "提交中…" : option}
            </button>
          ))
        ) : item.kind === "error" ? (
          <button
            type="button"
            className="tb-waiting-btn"
            onClick={() => onSelect(item.sessionKey)}
          >
            打开
          </button>
        ) : (
          <button
            type="button"
            className="tb-waiting-btn"
            onClick={() => onSelect(item.sessionKey)}
          >
            {isSecret || isPermission ? "去处理" : "去回复"}
          </button>
        )}
        <div className="tb-waiting-tools">
          {narrow && <SessionActionButtons
            sessionKey={item.sessionKey}
            onSelect={inline ? onSelect : undefined}
            onPeek={onPeek}
            onPin={onPin}
          />}
          <button
            type="button"
            className="tb-waiting-btn"
            data-tone="muted"
            disabled={busy}
            onClick={() => onSnooze(item)}
          >
            {narrow ? "稍后 1 小时" : "稍后"}
          </button>
        </div>
      </div>}
      {errorText ? (
        <div className="tb-waiting-error" role="alert">{errorText}</div>
      ) : null}
    </div>
  );
}

function DispatchRow({
  dispatch,
  narrow,
  decision,
  linkedRuns,
  onSnooze,
  sessionName,
  offline,
  relativeTime,
  expanded,
  onToggleExpand,
  onSelect,
  onPeek,
  onPin,
  onCancel,
  onAccept,
}: {
  dispatch: CliBoardDispatch;
  narrow: boolean;
  decision?: CliBoardWaitingItem;
  linkedRuns?: CliBoardRun[];
  onSnooze(item: CliBoardWaitingItem): void;
  sessionName: string;
  offline: boolean;
  relativeTime: string;
  expanded: boolean;
  onToggleExpand(id: string): void;
  onSelect(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
  onCancel?(dispatch: CliBoardDispatch): void;
  onAccept(id: string): Promise<void>;
}) {
  const [accepting, setAccepting] = useState(false);
  const statusLabel = BOARD_DISPATCH_STATUS_LABEL[dispatch.status];
  const hasCriteria = dispatch.doneWhen.length > 0;
  const hasLinkedRuns = Boolean(linkedRuns?.length);
  const hasExpandable = hasCriteria || hasLinkedRuns;
  const expandLabel = hasCriteria && hasLinkedRuns
    ? (expanded ? "收起详情" : "展开详情")
    : hasLinkedRuns
      ? (expanded ? "收起关联协作" : "展开关联协作")
      : "完成标准";
  const accepted = dispatch.status === "accepted";
  const question = dispatch.status === "needs_user" ? dispatch.question || decision?.text : undefined;
  const criteria = expanded && hasCriteria ? (
    <ul className="tb-criteria" aria-label="完成标准">
      {dispatch.doneWhen.map((criterion, index) => (
        <li key={`${dispatch.id}-${index}`}>
          <span className="tb-check" data-checked={accepted ? "1" : undefined} aria-hidden="true">
            {accepted ? <Check size={10} strokeWidth={2.6} /> : null}
          </span>
          <span>{criterion}</span>
        </li>
      ))}
    </ul>
  ) : null;
  const showDecisions = dispatch.status === "needs_user" && Boolean(onCancel) && (!narrow || expanded);
  return (
    <div className={decision ? "tb-dispatch-item tb-waiting-item" : "tb-dispatch-item"}
      data-kind={decision?.kind} data-status={dispatch.status} data-expanded={expanded ? "1" : undefined}>
      <div className="tb-dispatch-row">
        <button
          type="button"
          className="tb-row-main"
          aria-expanded={narrow ? expanded : undefined}
          onClick={() => narrow ? onToggleExpand(dispatch.id) : onSelect(dispatch.sessionKey)}
        >
          <span
            className="tb-dot"
            data-status={dispatch.status}
            role="img"
            aria-label={statusLabel}
            title={statusLabel}
          />
          <span className="tb-dispatch-body">
            {narrow || decision ? (
              <span className="tb-waiting-head">
                <span className="tb-dispatch-title" title={dispatch.title}>{dispatch.title}</span>
                <span
                  className={decision ? "tb-run-status tb-waiting-tag" : "tb-run-status"}
                  data-kind={decision?.kind}
                  data-status={dispatch.status}
                >
                  {statusLabel}
                </span>
              </span>
            ) : <span className="tb-dispatch-title" title={dispatch.title}>{dispatch.title}</span>}
            <span className="tb-dispatch-meta">
              <span className="tb-meta-bot">{dispatch.botName}</span>
              {(offline || sessionName !== dispatch.title) && <>
                <span className="tb-meta-sep" aria-hidden="true">·</span>
                <span className="tb-meta-session" data-offline={offline ? "1" : undefined} title={offline ? `${sessionName}（离线）` : sessionName}>
                  {sessionName === dispatch.title ? "离线" : sessionName}
                </span>
              </>}
              {dispatch.reworkCount > 0 ? (
                <>
                  <span className="tb-meta-sep" aria-hidden="true">·</span>
                  <span className="tb-meta-rework">返工 {dispatch.reworkCount}/2</span>
                </>
              ) : null}
              {relativeTime ? (
                <>
                  <span className="tb-meta-sep" aria-hidden="true">·</span>
                  <span className="tb-meta-time">{relativeTime}</span>
                </>
              ) : null}
            </span>
            {(!narrow || expanded) && dispatch.checks.map((check, index) => (
              <span className="tb-task-sub tb-task-wait" data-ok={check.ok} key={index}>{dispatchCheckLine(check)}</span>
            ))}
            {question && question !== dispatch.title ? (
              <span className="tb-dispatch-question" title={question}>{question}</span>
            ) : null}
            {!expanded && hasLinkedRuns ? <DispatchLinkedPreview runs={linkedRuns!} dispatchTitle={dispatch.title} /> : null}
          </span>
          {narrow && <ChevronRight className="tb-chevron" size={16} aria-hidden="true" />}
        </button>
        {!narrow && <div className="tb-row-actions">
          <SessionActionButtons sessionKey={dispatch.sessionKey} onPeek={onPeek} onPin={onPin} />
          {onCancel && isDispatchOpen(dispatch.status) && dispatch.status !== "needs_user" ? (
            <button
              type="button"
              className="tb-action-btn"
              aria-label="取消派活"
              title="取消派活"
              onClick={() => onCancel(dispatch)}
            >
              <X size={14} aria-hidden="true" />
            </button>
          ) : null}
          {hasExpandable ? (
            <button
              type="button"
              className="tb-expand-btn"
              aria-expanded={expanded}
              aria-label={expandLabel}
              title={expandLabel}
              onClick={() => onToggleExpand(dispatch.id)}
            >
              <ChevronRight size={14} aria-hidden="true" />
            </button>
          ) : null}
        </div>}
      </div>
      {narrow && criteria}
      {expanded && linkedRuns?.map(run => {
        const activity = runActivity(run);
        const sameTitle = run.title.trim() === dispatch.title.trim();
        const runBrief = !isBoardRunOpen(run.status) && run.summary
          ? buildTeamReportBrief({ body: run.summary }).brief
          : "";
        const cleanRunBrief = runBrief && runBrief.trim() !== run.title.trim() && runBrief.trim() !== dispatch.title.trim()
          ? runBrief
          : "";
        return (
          <div key={run.id} className="tb-linked-run" data-status={run.status}>
            <div className="tb-linked-run-head">
              <span
                className="tb-run-status"
                data-status={run.status}
                data-success={activity.allSucceeded || undefined}
                data-obstacles={activity.hasObstacles ? "1" : undefined}
              >
                {activity.label}
              </span>
              {sameTitle ? (
                <strong className="tb-linked-run-title">关联协作</strong>
              ) : (
                <strong className="tb-linked-run-title" title={run.title}>{run.title}</strong>
              )}
              {activity.resultLine ? (
                <span className="tb-run-result" data-obstacles={activity.hasObstacles ? "1" : undefined}>
                  {activity.resultLine}
                </span>
              ) : null}
            </div>
            {cleanRunBrief ? <p className="tb-run-summary" data-expanded="1" title={cleanRunBrief}>{cleanRunBrief}</p> : null}
            <RunSteps run={run} narrow={narrow} onSelect={onSelect} onPeek={onPeek} onPin={onPin} />
          </div>
        );
      })}
      {showDecisions ? (
        <div className="tb-decisions">
          <div className="tb-seg">
            <button type="button" disabled={accepting} onClick={async () => {
              setAccepting(true);
              try { await onAccept(dispatch.id); }
              finally { setAccepting(false); }
            }}>算完成</button>
            <button type="button" data-tone="danger" disabled={accepting} onClick={() => onCancel!(dispatch)}>取消这一单</button>
          </div>
          {!narrow && decision && <>
            <button type="button" className="tb-waiting-btn" onClick={() => onSelect(dispatch.sessionKey)}>去回复</button>
            <button type="button" className="tb-waiting-btn" data-tone="muted"
              disabled={accepting} onClick={() => onSnooze(decision)}>稍后</button>
          </>}
        </div>
      ) : null}
      {!narrow && criteria}
      {narrow && expanded && (
        <div className="tb-waiting-actions">
          <SessionActionButtons sessionKey={dispatch.sessionKey} onSelect={onSelect} onPeek={onPeek} onPin={onPin} />
          {decision && <button type="button" className="tb-waiting-btn" data-tone="muted"
            disabled={accepting} onClick={() => onSnooze(decision)}>稍后 1 小时</button>}
          {onCancel && dispatch.status !== "needs_user" && (
            <button type="button" className="tb-waiting-btn" data-tone="danger" onClick={() => onCancel(dispatch)}>取消派活</button>
          )}
        </div>
      )}
    </div>
  );
}

function RunTaskRow({
  task,
  narrow,
  allTasks,
  onSelect,
  onPeek,
  onPin,
}: {
  task: CliBoardTask;
  narrow: boolean;
  allTasks: readonly CliBoardTask[];
  onSelect(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  const waitingText = formatWaitingDependencies(task, allTasks);
  const errorNote = (task.status === "failed" || task.status === "blocked") && task.note ? publicTaskFailure(task.note) : null;
  const assignee = task.workerName || task.role;
  const assigneeTitle = task.workerName && task.role ? `${task.workerName} · ${task.role}` : assignee;
  const content = (
    <>
      <TaskStatusIcon status={task.status} />
      <span className="tb-task-body">
        <span className="tb-task-top">
          <span className="tb-task-title" title={task.title}>{task.title}</span>
          {!narrow && assignee ? (
            <span className="tb-task-worker" title={assigneeTitle}>{assignee}</span>
          ) : null}
        </span>
        {narrow && <span className="tb-task-byline">
          <span aria-hidden="true">{BOARD_TASK_STATUS_LABEL[task.status]}</span>
          {assigneeTitle && <span className="tb-task-worker">{assigneeTitle}</span>}
        </span>}
        {!task.sessionKey && (task.status === "failed" || task.status === "blocked") && (
          <span className="tb-task-sub tb-task-wait">未关联会话</span>
        )}
        {waitingText ? (
          <span className="tb-task-sub tb-task-wait">{waitingText}</span>
        ) : errorNote ? (
          <span className="tb-task-sub tb-task-error" title={errorNote}>{errorNote}</span>
        ) : narrow && task.note ? (
          <span className="tb-task-sub tb-task-wait">{task.note}</span>
        ) : null}
      </span>
    </>
  );

  return (
    <div className="tb-task-row" data-status={task.status} data-clickable={task.sessionKey ? "1" : "0"}>
      {task.sessionKey ? (
        <button
          type="button"
          className="tb-task-main"
          onClick={() => onSelect(task.sessionKey!)}
        >
          {content}
        </button>
      ) : (
        <div className="tb-task-main is-static">
          {content}
        </div>
      )}
      {task.sessionKey ? (
        <div className="tb-row-actions">
          <SessionActionButtons sessionKey={task.sessionKey} onPeek={onPeek} onPin={onPin} />
        </div>
      ) : null}
    </div>
  );
}

function RunSteps({ run, narrow, onSelect, onPeek, onPin }: Pick<TaskBoardProps, "onSelect" | "onPeek" | "onPin"> & {
  run: CliBoardRun;
  narrow: boolean;
}) {
  const held = run.heldCount ?? 0;
  if (!run.tasks.length && !held) return null;
  return (
    <div className="tb-task-list">
      {held > 0 && <span className="tb-task-sub tb-task-wait">{held} 条协作消息待投递</span>}
      {narrow && run.tasks.length > 0 && <span className="tb-steps-heading">子任务 · {run.tasks.length}</span>}
      {run.tasks.map((task) => (
        <RunTaskRow
          key={task.id}
          task={task}
          narrow={narrow}
          allTasks={run.tasks}
          onSelect={onSelect}
          onPeek={onPeek}
          onPin={onPin}
        />
      ))}
    </div>
  );
}

function DispatchLinkedPreview({ runs, dispatchTitle }: { runs: readonly CliBoardRun[]; dispatchTitle: string }) {
  const run = runs.find(entry => entry.tasks.some(task => task.status === "failed" || task.status === "blocked")) ?? runs[0];
  if (!run) return null;
  const activity = runActivity(run);
  return (
    <span className="tb-linked-preview">
      <RunActivitySummary run={run} activity={activity} dispatchTitle={dispatchTitle} linkedCount={runs.length} />
    </span>
  );
}

function RunActivitySummary({ run, activity, dispatchTitle, linkedCount }: {
  run: CliBoardRun;
  activity: ReturnType<typeof runActivity>;
  dispatchTitle?: string;
  linkedCount?: number;
}) {
  const live = isBoardRunOpen(run.status);
  const total = run.tasks.length;
  const step = live
    ? run.tasks.find(task => task.status === "running")
      ?? run.tasks.find(task => task.status === "ready" || task.status === "waiting")
    : undefined;
  const obstacles = activity.hasObstacles ? "1" : undefined;
  if (!linkedCount && !total) return null;
  return (
    <>
      <span className="tb-run-progress">
        {linkedCount && (
          <span className="tb-linked-badge" data-success={activity.allSucceeded || undefined} data-obstacles={obstacles}>
            {linkedCount > 1 ? `协作（${linkedCount}）` : "协作"} · {activity.label}
          </span>
        )}
        {activity.resultLine && <span className="tb-run-result" data-obstacles={obstacles}>{activity.resultLine}</span>}
        {step && step.title.trim() !== run.title.trim() && step.title.trim() !== dispatchTitle?.trim() && (
          <span className="tb-run-step">{BOARD_TASK_STATUS_LABEL[step.status]} · {step.title}</span>
        )}
      </span>
      {live && total > 0 && (
        <span className="tb-progress-track" aria-hidden="true">
          <span style={{ width: `${100 * activity.succeeded / total}%` }} />
        </span>
      )}
    </>
  );
}

function RunCard({
  run,
  narrow,
  leadTitle,
  leadOffline,
  relativeTime,
  sourceDispatch,
  onSelect,
  onPeek,
  onPin,
}: {
  run: CliBoardRun;
  narrow: boolean;
  leadTitle: string;
  leadOffline: boolean;
  relativeTime: string;
  sourceDispatch?: CliBoardDispatch;
  onSelect(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  const [open, setOpen] = useState(false);
  const activity = runActivity(run);
  const isOpen = isBoardRunOpen(run.status);
  const brief = !isOpen && run.summary ? buildTeamReportBrief({ body: run.summary }).brief : "";
  const cleanBrief = brief && brief.trim() !== run.title.trim() && brief.trim() !== run.shortTitle ? brief : "";
  const leadLabel = leadTitle.trim() === run.title.trim() || leadTitle.trim() === run.shortTitle
    ? "打开主控会话"
    : narrow
      ? `主控 · ${leadTitle}`
      : leadTitle;
  return (
    <article className="tb-run-card" data-status={run.status} data-expanded={open ? "1" : undefined}>
      <div className="tb-run-trigger-row">
        <button type="button" className="tb-row-main" aria-expanded={open} onClick={() => setOpen(value => !value)}>
          <span className="tb-dispatch-body">
            <span className="tb-run-meta-head">
              <span
                className="tb-run-status"
                data-status={run.status}
                data-success={activity.allSucceeded || undefined}
                data-obstacles={activity.hasObstacles ? "1" : undefined}
              >
                {activity.label}
              </span>
              {relativeTime ? <span className="tb-meta-time">{relativeTime}</span> : null}
            </span>
            <strong className="tb-run-title" title={run.title}>{open ? run.title : run.shortTitle || run.title}</strong>
            <RunActivitySummary run={run} activity={activity} />
            {!open && cleanBrief ? (
              <span className="tb-run-summary" title={cleanBrief}>{cleanBrief}</span>
            ) : null}
          </span>
          <ChevronRight className="tb-chevron" size={16} aria-hidden="true" />
        </button>
        {!narrow ? (
          <div className="tb-row-actions">
            <SessionActionButtons sessionKey={run.leadKey} onPeek={onPeek} onPin={onPin} />
          </div>
        ) : null}
      </div>
      {open ? (
        <div className="tb-run-details">
          <header className="tb-run-head">
            <button
              type="button"
              className="tb-run-lead"
              data-offline={leadOffline ? "1" : undefined}
              title={leadOffline ? `${leadTitle}（离线）` : leadTitle}
              onClick={() => onSelect(run.leadKey)}
            >
              {leadLabel}
            </button>
            {narrow && <SessionActionButtons sessionKey={run.leadKey} onPeek={onPeek} onPin={onPin} />}
          </header>
          {sourceDispatch ? (
            <div className="tb-run-origin" title={`来自 ${sourceDispatch.botName} 派活「${sourceDispatch.title}」`}>
              来自 {sourceDispatch.botName} 派活{sourceDispatch.title !== run.title && `「${sourceDispatch.title}」`}
            </div>
          ) : null}
          {cleanBrief ? <p className="tb-run-summary" data-expanded="1" title={cleanBrief}>{cleanBrief}</p> : null}
          <RunSteps run={run} narrow={narrow} onSelect={onSelect} onPeek={onPeek} onPin={onPin} />
        </div>
      ) : null}
    </article>
  );
}

export function TaskBoard({
  suspended = false,
  stream,
  sessions,
  titleOf,
  onSelect,
  onPeek,
  onPin,
  onBack,
  settings,
  paused = false,
  pauseBusy = false,
  onTogglePause,
  storageScope,
  onAnswerRequest,
  permissionDetail,
}: TaskBoardProps) {
  // A suspended phone board must keep its scroll container and row state
  // even if the foreground session temporarily switches to a wide layout.
  const narrow = usePhoneWidth() || suspended;
  const snoozeKey = waitingSnoozeStorageKey(storageScope);
  const [board, setBoard] = useState<CliBoard | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState("");
  const [tab, setTab] = useState<BoardTab>("active");
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());
  const [expandedWaiting, setExpandedWaiting] = useState<ReadonlySet<string>>(() => new Set());
  const [snoozes, setSnoozes] = useState<WaitingSnoozeMap>(() => readWaitingSnoozes(snoozeKey, Date.now()));
  const [busyWaiting, setBusyWaiting] = useState<Readonly<Record<string, string>>>({});
  const [waitingErrors, setWaitingErrors] = useState<Readonly<Record<string, string>>>({});
  const [cancelling, setCancelling] = useState<CliBoardDispatch | null>(null);
  const inFlight = useRef<AbortController | null>(null);
  const lastLoadAt = useRef(0);
  const lastAttentionSig = useRef<string | null>(null);
  const lastRequestsSig = useRef(new Map<string, string>());
  const loadedSnoozeKey = useRef(snoozeKey);
  const busyWaitingRef = useRef(new Set<string>());

  useEffect(() => {
    if (loadedSnoozeKey.current === snoozeKey) return;
    loadedSnoozeKey.current = snoozeKey;
    setExpanded(new Set());
    setExpandedWaiting(new Set());
    setWaitingErrors({});
    setCancelling(null);
    setSnoozes(readWaitingSnoozes(snoozeKey, Date.now()));
  }, [snoozeKey]);

  const load = useCallback(async () => {
    inFlight.current?.abort();
    const controller = new AbortController();
    inFlight.current = controller;
    lastLoadAt.current = Date.now();
    try {
      const next = await fetchBoard(controller.signal);
      if (controller.signal.aborted) return;
      // Only the first load sets the baseline. After that, attention is compared with the previous attention message:
      // the board also lists sessions attention leaves out, so the two signatures may never match.
      if (lastAttentionSig.current === null) lastAttentionSig.current = boardAttentionSignature(next);
      setBoard(next);
      setError("");
    } catch (cause) {
      if (controller.signal.aborted) return;
      setError(cliErrorText(cause, "动态列表读取失败"));
    } finally {
      if (inFlight.current === controller) inFlight.current = null;
    }
  }, []);

  useEffect(() => {
    if (suspended) return;
    let debounceTimer: ReturnType<typeof setTimeout> | undefined;
    let pollTimer: ReturnType<typeof setInterval> | undefined;

    const stopPoll = () => {
      if (pollTimer !== undefined) {
        clearInterval(pollTimer);
        pollTimer = undefined;
      }
    };
    const startPoll = () => {
      stopPoll();
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      pollTimer = setInterval(() => {
        if (typeof document === "undefined" || document.visibilityState !== "hidden") {
          void load();
        }
      }, REFRESH_INTERVAL_MS);
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "hidden") {
        stopPoll();
        return;
      }
      if (Date.now() - lastLoadAt.current >= REFRESH_INTERVAL_MS) {
        void load();
      }
      startPoll();
    };

    const scheduleLoad = () => {
      if (debounceTimer !== undefined) clearTimeout(debounceTimer);
      const sinceLast = Date.now() - lastLoadAt.current;
      const waitMs = Math.max(STREAM_DEBOUNCE_MS, STREAM_THROTTLE_MS - sinceLast);
      debounceTimer = setTimeout(() => {
        debounceTimer = undefined;
        void load();
      }, waitMs);
    };

    const off = stream.on((event) => {
      if (event.type !== "message") return;
      const message = event.message;
      const msgType: string = message.type;
      if (msgType === "attention") {
        const sig = attentionSignature(message);
        if (sig === lastAttentionSig.current) return;
        lastAttentionSig.current = sig;
        scheduleLoad();
        return;
      }
      if (message.type === "requests") {
        const sig = message.requests.map((r) => `${r.id}:${r.summary}:${r.expiresAt}`).join("|");
        if (lastRequestsSig.current.get(message.key) === sig) return;
        lastRequestsSig.current.set(message.key, sig);
        scheduleLoad();
        return;
      }
      if (message.type === "request.resolved") {
        lastRequestsSig.current.delete(message.key);
        scheduleLoad();
        return;
      }
      if (msgType !== "cli.team" && msgType !== "team") return;
      scheduleLoad();
    });

    void load();
    startPoll();
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }

    return () => {
      off();
      if (debounceTimer !== undefined) clearTimeout(debounceTimer);
      stopPoll();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
      inFlight.current?.abort();
      inFlight.current = null;
    };
  }, [stream, load, suspended]);

  const sessionsByKey = useMemo(
    () => new Map<CliSessionKey, CliSessionView>(sessions.map((entry) => [entry.key, entry])),
    [sessions],
  );

  const resolveTitle = useCallback((key: CliSessionKey): string => {
    const provided = titleOf(key).trim();
    if (provided) return provided;
    const found = sessionsByKey.get(key);
    return found ? sessionTitle(found) : key;
  }, [sessionsByKey, titleOf]);

  const split = useMemo(
    () => (board ? splitBoard(board) : { active: { dispatches: [], runs: [] }, ended: { dispatches: [], runs: [] }, activeCount: 0 }),
    [board],
  );

  // Build across all dispatches so an ended collaboration card still links to an open/reviewing dispatch.
  const dispatchByRun = useMemo(
    () => (board ? dispatchByTeamRun(board.dispatches, board.runs) : new Map<string, CliBoardDispatch>()),
    [board],
  );

  const toggleExpand = useCallback((id: string) => {
    setExpanded((current) => {
      const next = new Set(current);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  const toggleWaitingExpand = useCallback((id: string) => {
    setExpandedWaiting((current) => {
      const next = new Set(current);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  const resolveWaitingTitle = useCallback((item: CliBoardWaitingItem): string => {
    const found = sessionsByKey.get(item.sessionKey);
    if (found) {
      const provided = titleOf(item.sessionKey).trim();
      if (provided) return provided;
      return sessionTitle(found);
    }
    return item.sessionTitle.trim() || resolveTitle(item.sessionKey);
  }, [sessionsByKey, titleOf, resolveTitle]);

  const handleSnooze = useCallback((item: CliBoardWaitingItem) => {
    const at = Date.now();
    if (item.kind === "decide" && item.dispatchId) {
      const id = item.dispatchId;
      setExpanded(current => {
        const next = new Set(current);
        next.delete(id);
        return next;
      });
    }
    setExpandedWaiting(current => {
      const next = new Set(current);
      next.delete(item.id);
      return next;
    });
    setSnoozes((current) => {
      const next = snoozeWaitingItem(current, item, at);
      writeWaitingSnoozes(snoozeKey, next, at);
      return next;
    });
  }, [snoozeKey]);

  const handleAnswer = useCallback(async (
    item: CliBoardWaitingItem,
    decision: CliAnswerDecision,
    answers?: Record<string, string>,
    busyKey?: string,
  ) => {
    if (!item.requestId || busyWaitingRef.current.has(item.id)) return;
    busyWaitingRef.current.add(item.id);
    setBusyWaiting((current) => ({ ...current, [item.id]: busyKey ?? decision }));
    setWaitingErrors((current) => {
      if (!(item.id in current)) return current;
      const next = { ...current };
      delete next[item.id];
      return next;
    });
    try {
      if (onAnswerRequest) {
        await onAnswerRequest(item.sessionKey, item.requestId, decision, answers);
      } else {
        await answerRequest(item.requestId, decision, answers);
      }
      setBoard((current) => current
        ? { ...current, waiting: current.waiting?.filter((entry) => entry.id !== item.id) }
        : current);
      void load();
    } catch (cause) {
      setWaitingErrors((current) => ({ ...current, [item.id]: waitingAnswerErrorText(cause) }));
      if (cause instanceof CliApiError && cause.code === "not_found") void load();
    } finally {
      busyWaitingRef.current.delete(item.id);
      setBusyWaiting((current) => {
        if (!(item.id in current)) return current;
        const next = { ...current };
        delete next[item.id];
        return next;
      });
    }
  }, [onAnswerRequest, load]);

  const current = tab === "active" ? split.active : split.ended;
  const visibleWaiting = visibleWaitingItems(board?.waiting, snoozes, Date.now());
  const showWaiting = tab === "active" && visibleWaiting.length > 0;
  const later = tab === "active" ? (board?.waiting ?? []).filter(item => !visibleWaiting.includes(item)) : [];
  const hasContent = showWaiting || later.length > 0 || current.dispatches.length > 0 || current.runs.length > 0;
  const now = board && board.at > 0 ? board.at : Date.now();

  // Only a live decision for this exact dispatch and session can take its actions
  // into the waiting section. Restore snoozed decisions from the same list.
  const decisions = new Map<string, CliBoardDispatch>();
  const dispatches = tab === "active" ? current.dispatches.filter(dispatch => {
    if (dispatch.status !== "needs_user") return true;
    const item = board?.waiting?.find(entry => entry.kind === "decide" && entry.dispatchId === dispatch.id
      && entry.sessionKey === dispatch.sessionKey);
    if (!item) return true;
    decisions.set(item.id, dispatch);
    return false;
  }) : current.dispatches;

  const { runs, linked } = groupBoardRuns(current);

  function restore(id: string) {
    const next = { ...snoozes };
    delete next[id];
    writeWaitingSnoozes(snoozeKey, next);
    setSnoozes(next);
  }

  function renderDispatch(dispatch: CliBoardDispatch, decision?: CliBoardWaitingItem) {
    const session = sessionsByKey.get(dispatch.sessionKey);
    return (
      <DispatchRow
        key={decision?.id ?? dispatch.id}
        dispatch={dispatch}
        narrow={narrow}
        decision={decision}
        linkedRuns={linked.get(dispatch.id)}
        onSnooze={handleSnooze}
        sessionName={decision ? resolveWaitingTitle(decision) : resolveTitle(dispatch.sessionKey)}
        offline={session ? !session.online : false}
        relativeTime={formatRelativeTime(decision?.since ?? (dispatch.updatedAt || dispatch.createdAt), now)}
        expanded={expanded.has(dispatch.id)}
        onToggleExpand={toggleExpand}
        onSelect={onSelect}
        onPeek={onPeek}
        onPin={onPin}
        onCancel={isDispatchOpen(dispatch.status) ? setCancelling : undefined}
        onAccept={async (id) => {
          try {
            await acceptDispatch(id);
            await load();
          } catch (cause) {
            setError(cliErrorText(cause, "验收派活失败"));
          }
        }}
      />
    );
  }

  return (
    <section className="task-board" hidden={suspended} aria-label="动态" aria-busy={!board && !error}>
      <header className="tb-head">
        {onBack ? (
          <button type="button" className="tb-icon tb-back" aria-label="返回会话目录" onClick={onBack}>
            <ArrowLeft size={16} />
          </button>
        ) : null}
        <div className="tb-title">
          {narrow && <Activity size={18} className="tb-title-icon" aria-hidden="true" />}
          <h2>动态</h2>
        </div>
        <div className="tb-tools">
          <div
            className="tb-seg"
            role="tablist"
            aria-label="动态状态"
            onKeyDown={(event) => {
              if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
                event.preventDefault();
                event.currentTarget.querySelector<HTMLButtonElement>('[role="tab"][aria-selected="false"]')?.focus();
                setTab(tab === "active" ? "ended" : "active");
              }
            }}
          >
            <button
              type="button"
              role="tab"
              tabIndex={tab === "active" ? 0 : -1}
              aria-selected={tab === "active"}
              onClick={() => setTab("active")}
            >
              当前
            </button>
            <button
              type="button"
              role="tab"
              tabIndex={tab === "ended" ? 0 : -1}
              aria-selected={tab === "ended"}
              onClick={() => setTab("ended")}
            >
              已结束
            </button>
          </div>
          {narrow && <button type="button" className="tb-icon" aria-label="刷新动态" disabled={refreshing || !board}
            onClick={async () => {
              setRefreshing(true);
              try { await load(); }
              finally { setRefreshing(false); }
            }}>
            <RefreshCw size={17} aria-hidden="true" />
          </button>}
          {settings ? <div className="tb-settings">{settings}</div> : null}
          {onTogglePause ? (
            <button
              type="button"
              className="tb-pause-btn"
              data-paused={paused ? "1" : undefined}
              disabled={pauseBusy}
              onClick={() => void onTogglePause(!paused)}
            >
              {paused ? "恢复" : "全部暂停"}
            </button>
          ) : null}
        </div>
      </header>

      {error && board ? (
        <div className="tb-banner" role="alert">
          <span>{error}</span>
          <button type="button" onClick={() => void load()}>重试</button>
        </div>
      ) : null}

      <div className="tb-scroll" key={narrow ? tab : "board"}>
        {!board ? (
          <div className={`tb-state${error ? " is-error" : ""}`} role={error ? "alert" : "status"}>
            {error ? (
              <>
                <span>{error}</span>
                <button type="button" onClick={() => void load()}>重试</button>
              </>
            ) : "正在读取…"}
          </div>
        ) : !hasContent ? (
          <div className="tb-state" role="status">
            {tab === "active" ? "当前没有动态" : "近 24 小时没有结束的任务"}
          </div>
        ) : (
          <div className="tb-body">
            {showWaiting ? (
              <section className="tb-section" aria-label="等你处理">
                <h3 className="tb-section-head">
                  <span>等你处理</span>
                  <small>{visibleWaiting.length}</small>
                </h3>
                <div className="tb-dispatch-list">
                  {visibleWaiting.map((item) => {
                    const dispatch = decisions.get(item.id);
                    return dispatch ? renderDispatch(dispatch, item) : <WaitingRow
                      key={item.id}
                      item={item}
                      narrow={narrow}
                      sessionName={resolveWaitingTitle(item)}
                      relativeTime={formatRelativeTime(item.since, now)}
                      detail={item.requestKind === "permission" && item.requestId ? permissionDetail?.(item.sessionKey, item.requestId)?.trim() : undefined}
                      expanded={expandedWaiting.has(item.id)}
                      busyAction={busyWaiting[item.id]}
                      errorText={waitingErrors[item.id]}
                      onToggleExpand={toggleWaitingExpand}
                      onSelect={onSelect}
                      onPeek={onPeek}
                      onPin={onPin}
                      onAnswer={(target, decision, answers, busyKey) => { void handleAnswer(target, decision, answers, busyKey); }}
                      onSnooze={handleSnooze}
                    />;
                  })}
                </div>
              </section>
            ) : null}

            {dispatches.length > 0 ? (
              <section className="tb-section" aria-label="派活">
                <h3 className="tb-section-head">
                  <span>派活</span>
                  <small>{dispatches.length}</small>
                  {tab === "ended" && <small className="tb-time-range">近 24 小时</small>}
                </h3>
                <div className="tb-dispatch-list">
                  {dispatches.map(dispatch => renderDispatch(dispatch))}
                </div>
              </section>
            ) : null}

            {runs.length > 0 ? (
              <section className="tb-section" aria-label="协作">
                <h3 className="tb-section-head">
                  <span>协作</span>
                  <small>{runs.length}</small>
                  {tab === "ended" && <small className="tb-time-range">近 24 小时</small>}
                </h3>
                <div className="tb-run-list">
                  {runs.map((run) => {
                    const lead = sessionsByKey.get(run.leadKey);
                    return (
                      <RunCard
                        key={run.id}
                        run={run}
                        narrow={narrow}
                        leadTitle={resolveTitle(run.leadKey)}
                        leadOffline={lead ? !lead.online : false}
                        relativeTime={formatRelativeTime(
                          isBoardRunOpen(run.status)
                            ? (run.updatedAt || run.createdAt)
                            : (run.finishedAt || run.updatedAt || run.createdAt),
                          now,
                        )}
                        sourceDispatch={dispatchByRun.get(run.id)}
                        onSelect={onSelect}
                        onPeek={onPeek}
                        onPin={onPin}
                      />
                    );
                  })}
                </div>
              </section>
            ) : null}
            {later.length > 0 && (
              <details className="tb-later">
                <summary>稍后处理 · {later.length}</summary>
                {later.map(item => (
                  <div key={item.id}>
                    <span>{waitingPrompt(item, narrow)}
                      <small>{new Date(snoozes[item.id].until).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })} 回到列表</small>
                    </span>
                    <button type="button" className="tb-waiting-btn" onClick={() => restore(item.id)}>放回</button>
                  </div>
                ))}
              </details>
            )}
          </div>
        )}
      </div>
      {cancelling ? (
        <ConfirmDialog
          open
          title="取消派活"
          confirmLabel={narrow ? "确认取消" : undefined}
          cancelLabel={narrow ? "保留派活" : undefined}
          description={cancelling.title ? `取消派活「${cancelling.title}」？` : "取消当前派活？"}
          onClose={() => setCancelling(null)}
          onConfirm={async () => {
            const target = cancelling;
            setCancelling(null);
            try {
              await cancelDispatch({ id: target.id });
              await load();
            } catch (cause) {
              setError(cliErrorText(cause, "取消派活失败"));
            }
          }}
        />
      ) : null}
    </section>
  );
}
