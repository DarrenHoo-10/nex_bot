// Task overview ("任务") pane: summarizes Bot dispatches and collaboration runs.
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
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
  X,
} from "lucide-react";
import type { CliSessionKey, CliSessionView, ServerMessage } from "../../../shared/cli-agents";
import type {
  CliBoard,
  CliBoardDispatch,
  CliBoardRun,
  CliBoardTask,
  CliBoardTaskStatus,
} from "../../../shared/cli-board";
import { dispatchCheckLine } from "../../../shared/cli-dispatch";
import { ConfirmDialog } from "../ui/Dialog";
import { buildTeamReportBrief } from "./team";
import { acceptDispatch, cancelDispatch, cliErrorText, fetchBoard } from "./api";
import {
  BOARD_DISPATCH_STATUS_LABEL,
  BOARD_RUN_STATUS_LABEL,
  BOARD_TASK_STATUS_LABEL,
  dispatchByTeamRun,
  formatRelativeTime,
  formatWaitingDependencies,
  isBoardRunOpen,
  isDispatchOpen,
  splitBoard,
} from "./board";
import { sessionTitle } from "./session-model";
import type { CliStream } from "./stream";
import "./task-board.css";

const STREAM_DEBOUNCE_MS = 500;
const STREAM_THROTTLE_MS = 1_500;
const REFRESH_INTERVAL_MS = 15_000;

function boardDispatchSignature(board: CliBoard): string {
  const parts: string[] = [];
  for (const d of board.dispatches) {
    if (!isDispatchOpen(d.status)) continue;
    parts.push(`${d.sessionKey}:${d.id}:${d.status}:${d.reworkCount}:${d.question ?? ""}`);
  }
  parts.sort();
  return parts.join("|");
}

function attentionDispatchSignature(message: ServerMessage): string | null {
  if (message.type !== "attention") return null;
  const parts: string[] = [];
  for (const view of message.sessions) {
    if (!view.dispatch) continue;
    const d = view.dispatch;
    parts.push(`${view.key}:${d.id}:${d.status}:${d.reworkCount}:${d.question ?? ""}`);
  }
  parts.sort();
  return parts.join("|");
}

export interface TaskBoardProps {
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
  onPeek,
  onPin,
}: {
  sessionKey: CliSessionKey;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  if (!onPeek && !onPin) return null;
  return (
    <span className="tb-hover-actions">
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

function DispatchRow({
  dispatch,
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
  const accepted = dispatch.status === "accepted";
  return (
    <div className="tb-dispatch-item" data-status={dispatch.status} data-expanded={expanded ? "1" : undefined}>
      <div className="tb-dispatch-row">
        <button
          type="button"
          className="tb-row-main"
          onClick={() => onSelect(dispatch.sessionKey)}
        >
          <span
            className="tb-dot"
            data-status={dispatch.status}
            role="img"
            aria-label={statusLabel}
            title={statusLabel}
          />
          <span className="tb-dispatch-body">
            <span className="tb-dispatch-title" title={dispatch.title}>{dispatch.title}</span>
            <span className="tb-dispatch-meta">
              <span className="tb-meta-bot">{dispatch.botName}</span>
              <span className="tb-meta-sep" aria-hidden="true">·</span>
              <span className="tb-meta-session" data-offline={offline ? "1" : undefined} title={offline ? `${sessionName}（离线）` : sessionName}>
                {sessionName}
              </span>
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
            {dispatch.checks.map((check, index) => (
              <span className="tb-task-sub tb-task-wait" key={index}>{dispatchCheckLine(check)}</span>
            ))}
            {dispatch.status === "needs_user" && dispatch.question ? (
              <span className="tb-dispatch-question" title={dispatch.question}>{dispatch.question}</span>
            ) : null}
          </span>
        </button>
        <div className="tb-row-actions">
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
          {hasCriteria ? (
            <button
              type="button"
              className="tb-expand-btn"
              aria-expanded={expanded}
              aria-label="完成标准"
              title="完成标准"
              onClick={() => onToggleExpand(dispatch.id)}
            >
              <ChevronRight size={14} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      </div>
      {dispatch.status === "needs_user" && onCancel ? (
        <div className="tb-decisions">
          <div className="tb-seg">
            <button type="button" disabled={accepting} onClick={async () => {
              setAccepting(true);
              try { await onAccept(dispatch.id); }
              finally { setAccepting(false); }
            }}>算完成</button>
            <button type="button" disabled={accepting} onClick={() => onCancel(dispatch)}>取消这一单</button>
          </div>
        </div>
      ) : null}
      {expanded && hasCriteria ? (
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
      ) : null}
    </div>
  );
}

function RunTaskRow({
  task,
  allTasks,
  onSelect,
  onPeek,
  onPin,
}: {
  task: CliBoardTask;
  allTasks: readonly CliBoardTask[];
  onSelect(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  const waitingText = formatWaitingDependencies(task, allTasks);
  const errorNote = (task.status === "failed" || task.status === "blocked") && task.note ? task.note : null;
  const assignee = task.workerName || task.role;
  const assigneeTitle = task.workerName && task.role ? `${task.workerName} · ${task.role}` : assignee;
  const content = (
    <>
      <TaskStatusIcon status={task.status} />
      <span className="tb-task-body">
        <span className="tb-task-top">
          <span className="tb-task-title" title={task.title}>{task.title}</span>
          {assignee ? (
            <span className="tb-task-worker" title={assigneeTitle}>{assignee}</span>
          ) : null}
        </span>
        {waitingText ? (
          <span className="tb-task-sub tb-task-wait">{waitingText}</span>
        ) : errorNote ? (
          <span className="tb-task-sub tb-task-error" title={errorNote}>{errorNote}</span>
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

function RunCard({
  run,
  leadTitle,
  leadOffline,
  sourceDispatch,
  onSelect,
  onPeek,
  onPin,
}: {
  run: CliBoardRun;
  leadTitle: string;
  leadOffline: boolean;
  sourceDispatch?: CliBoardDispatch;
  onSelect(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  const ended = !isBoardRunOpen(run.status);
  return (
    <article className="tb-run-card" data-status={run.status}>
      <header className="tb-run-head">
        <strong className="tb-run-title" title={run.title}>{run.title}</strong>
        <span className="tb-run-status" data-status={run.status}>
          {BOARD_RUN_STATUS_LABEL[run.status]}
        </span>
        <button
          type="button"
          className="tb-run-lead"
          data-offline={leadOffline ? "1" : undefined}
          title={leadOffline ? `${leadTitle}（离线）` : leadTitle}
          onClick={() => onSelect(run.leadKey)}
        >
          {leadTitle}
        </button>
      </header>
      {sourceDispatch ? (
        <div className="tb-run-origin" title={`来自 ${sourceDispatch.botName} 派活「${sourceDispatch.title}」`}>
          来自 {sourceDispatch.botName} 派活「{sourceDispatch.title}」
        </div>
      ) : null}
      {run.tasks.length > 0 ? (
        <div className="tb-task-list">
          {run.tasks.map((task) => (
            <RunTaskRow
              key={task.id}
              task={task}
              allTasks={run.tasks}
              onSelect={onSelect}
              onPeek={onPeek}
              onPin={onPin}
            />
          ))}
        </div>
      ) : null}
      {ended && run.summary ? (() => {
        const brief = buildTeamReportBrief({ body: run.summary }).brief;
        return brief ? <p className="tb-run-summary" title={brief}>{brief}</p> : null;
      })() : null}
    </article>
  );
}

export function TaskBoard({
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
}: TaskBoardProps) {
  const [board, setBoard] = useState<CliBoard | null>(null);
  const [error, setError] = useState("");
  const [tab, setTab] = useState<BoardTab>("active");
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());
  const [cancelling, setCancelling] = useState<CliBoardDispatch | null>(null);
  const inFlight = useRef<AbortController | null>(null);
  const lastLoadAt = useRef(0);
  const lastAttentionSig = useRef<string | null>(null);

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
      if (lastAttentionSig.current === null) lastAttentionSig.current = boardDispatchSignature(next);
      setBoard(next);
      setError("");
    } catch (cause) {
      if (controller.signal.aborted) return;
      setError(cliErrorText(cause, "任务列表读取失败"));
    } finally {
      if (inFlight.current === controller) inFlight.current = null;
    }
  }, []);

  useEffect(() => {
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
      const msgType: string = event.message.type;
      if (msgType === "attention") {
        const sig = attentionDispatchSignature(event.message);
        if (sig === lastAttentionSig.current) return;
        lastAttentionSig.current = sig;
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
  }, [stream, load]);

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

  const current = tab === "active" ? split.active : split.ended;
  const hasContent = current.dispatches.length > 0 || current.runs.length > 0;
  const now = board && board.at > 0 ? board.at : Date.now();

  return (
    <section className="task-board" aria-label="任务" aria-busy={!board && !error}>
      <header className="tb-head">
        {onBack ? (
          <button type="button" className="tb-icon tb-back" aria-label="返回会话目录" onClick={onBack}>
            <ArrowLeft size={16} />
          </button>
        ) : null}
        <div className="tb-title">
          <h2>任务</h2>
        </div>
        <div className="tb-tools">
          <div className="tb-seg" role="tablist" aria-label="任务状态">
            <button
              type="button"
              role="tab"
              aria-selected={tab === "active"}
              onClick={() => setTab("active")}
            >
              进行中
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={tab === "ended"}
              onClick={() => setTab("ended")}
            >
              已结束
            </button>
          </div>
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

      <div className="tb-scroll">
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
            {tab === "active" ? "没有进行中的任务" : "24 小时内没有结束的任务"}
          </div>
        ) : (
          <div className="tb-body">
            {current.dispatches.length > 0 ? (
              <section className="tb-section" aria-label="派活">
                <h3 className="tb-section-head">
                  <span>派活</span>
                  <small>{current.dispatches.length}</small>
                </h3>
                <div className="tb-dispatch-list">
                  {current.dispatches.map((dispatch) => {
                    const session = sessionsByKey.get(dispatch.sessionKey);
                    return (
                      <DispatchRow
                        key={dispatch.id}
                        dispatch={dispatch}
                        sessionName={resolveTitle(dispatch.sessionKey)}
                        offline={session ? !session.online : false}
                        relativeTime={formatRelativeTime(dispatch.updatedAt || dispatch.createdAt, now)}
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
                  })}
                </div>
              </section>
            ) : null}

            {current.runs.length > 0 ? (
              <section className="tb-section" aria-label="协作">
                <h3 className="tb-section-head">
                  <span>协作</span>
                  <small>{current.runs.length}</small>
                </h3>
                <div className="tb-run-list">
                  {current.runs.map((run) => {
                    const lead = sessionsByKey.get(run.leadKey);
                    return (
                      <RunCard
                        key={run.id}
                        run={run}
                        leadTitle={resolveTitle(run.leadKey)}
                        leadOffline={lead ? !lead.online : false}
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
          </div>
        )}
      </div>
      {cancelling ? (
        <ConfirmDialog
          open
          title="取消派活"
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
