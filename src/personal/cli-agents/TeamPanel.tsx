// Floating collaboration ("协作") panel anchored to the lead session header.
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AlertTriangle, ChevronDown, ChevronRight, Eye, MoreHorizontal, PanelRight, Pause, Play, Square, XCircle } from "lucide-react";
import { cliPermissionLabel, hasCliFeature, type CliAnswerDecision, type CliDeviceView, type CliEngine, type CliRequestView, type CliSessionKey } from "../../../shared/cli-agents";
import { formatWorkerStats } from "../../../shared/cli-team";
import { userErrorText } from "../../lib/http-errors";
import { fetchTeamSettings } from "./api";
import { CliModelMenu, type LaunchChoice } from "./CliModelMenu";
import type { WaitingRequestTarget } from "./use-waiting-queue";
import { AGENT_LABEL } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";
import { Select } from "../ui/Select";
import { ReviewIssues } from "../components/ReviewIssues";
import { WorkerHandoffDialog, type WorkerHandoffTarget } from "../components/WorkerHandoffDialog";
import { reviewState } from "../review-phase";
import { useCliSessionActions } from "./session-actions";
import { usePhoneWidth } from "./use-phone-width";
import { permissionRequestResult } from "./waiting-queue";
import {
  buildTeamReportBrief,
  formatTeamStopReason,
  isRunLive,
  isWorkerLive,
  isWorkerWorking,
  remoteWorkerDeviceLabel,
  resolveWorkerRetryOptions,
  resolveWorkerRetryTarget,
  TEAM_RUN_STATUS_LABEL,
  TEAM_WORKER_STATUS_LABEL,
  type CliTeamRetryOptions,
  type CliTeamRunView,
  type CliTeamWorkerView,
} from "./team";

export interface TeamPanelProps {
  permissionDetail?(key: CliSessionKey, id: string): string | undefined;
  requestFor?(key: CliSessionKey, id: string): CliRequestView | undefined;
  onOpenWaitingRequest?(request: WaitingRequestTarget, opener: HTMLElement): void;
  runs: readonly CliTeamRunView[];
  selectedKey: CliSessionKey;
  onOpenSession(key: CliSessionKey): void;
  onPause(runId: string): Promise<void>;
  onResume(runId: string): Promise<void>;
  onCancel(runId: string): Promise<void>;
  onStopWorker(runId: string, workerName: string): Promise<void>;
  onRetryWorker?(runId: string, workerName: string, options?: CliTeamRetryOptions): Promise<void>;
  onHandoffDone?(): void | Promise<void>;
  onAnswer?(key: CliSessionKey, id: string, decision: CliAnswerDecision): Promise<void>;
  device?: CliDeviceView;
  devices?: readonly CliDeviceView[];
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}

/** True when Core supplies A2A handoff fields on this run (newer Core). Older Cores omit all of them. */
function runSupportsHandoff(run: CliTeamRunView): boolean {
  return run.workers.some(
    (worker) =>
      worker.canHandoff !== undefined
      || worker.stop !== undefined
      || worker.handedTo !== undefined
      || worker.takenFrom !== undefined,
  );
}

/** Keep failed workers visible in the panel so users can see why they failed; hide unused cancelled placeholders. */
function panelWorkers(workers: readonly CliTeamWorkerView[]): CliTeamWorkerView[] {
  return workers.filter((worker) => worker.unused !== true);
}

function failedReason(worker: CliTeamWorkerView): string {
  const summary = worker.summary?.trim();
  if (summary) return summary;
  return worker.sessionKey ? "已失败" : "启动失败";
}

function workerTone(status: CliTeamWorkerView["status"]): string {
  switch (status) {
    case "starting":
    case "running":
      return "running";
    case "waiting":
      return "waiting";
    case "reported":
      return "reported";
    case "failed":
      return "failed";
    default:
      return "stopped";
  }
}

function contextPercent(worker: CliTeamWorkerView): string | null {
  if (!worker.context?.window) return null;
  const pct = Math.min(100, Math.round((worker.context.used / worker.context.window) * 100));
  return `${pct}%`;
}

const EMPTY_LAUNCH_CHOICE: LaunchChoice = { model: "", effort: "" };

function RetryPicker({ engines, device, blocker, disabled, onRetry, onCancel }: {
  engines: readonly CliEngine[];
  device?: CliDeviceView;
  blocker?: string;
  disabled: boolean;
  onRetry(options: CliTeamRetryOptions): void;
  onCancel(): void;
}) {
  const [selection, setSelection] = useState<{ engine: CliEngine | undefined; choice: LaunchChoice }>(() => ({
    engine: blocker ? undefined : engines[0],
    choice: EMPTY_LAUNCH_CHOICE,
  }));
  const activeEngine = !blocker && selection.engine && engines.includes(selection.engine)
    ? selection.engine
    : (!blocker ? engines[0] : undefined);
  const canPickModels = Boolean(!blocker && activeEngine && device?.online && hasCliFeature(device.cliAgents, "models"));
  const activeChoice = activeEngine && selection.engine === activeEngine && canPickModels
    ? selection.choice
    : EMPTY_LAUNCH_CHOICE;

  useEffect(() => {
    if (selection.engine !== activeEngine || (!canPickModels && (selection.choice.model || selection.choice.effort))) {
      setSelection({ engine: activeEngine, choice: EMPTY_LAUNCH_CHOICE });
    }
  }, [activeEngine, canPickModels, selection.engine, selection.choice.model, selection.choice.effort]);

  if (blocker || !activeEngine) {
    return (
      <div className="na-team-worker-body">
        <div className="na-team-worker-reason" role="alert">{blocker || "没有可用的协作引擎"}</div>
        <div className="na-team-worker-meta">
          <button type="button" className="text-button" disabled>确认重试</button>
          <button type="button" className="text-button" disabled={disabled} onClick={onCancel}>取消</button>
        </div>
      </div>
    );
  }

  return (
    <div className="na-team-worker-body">
      <div className="na-team-worker-meta">
        <Select aria-label="引擎" value={activeEngine} disabled={disabled}
          options={engines.map((entry) => ({ value: entry, label: AGENT_LABEL[entry] }))}
          onChange={(engine) => setSelection({ engine: engine as CliEngine, choice: EMPTY_LAUNCH_CHOICE })}/>
        {canPickModels && device ? (
          <CliModelMenu
            key={`${device.id}:${activeEngine}`}
            deviceId={device.id}
            engine={activeEngine}
            live
            choice={activeChoice}
            onChange={(next) => setSelection({ engine: activeEngine, choice: next })}
            disabled={disabled}
          />
        ) : null}
      </div>
      <div className="na-team-worker-meta">
        <button type="button" className="text-button" disabled={disabled} onClick={() => onRetry({ engine: activeEngine, ...activeChoice })}>确认重试</button>
        <button type="button" className="text-button" disabled={disabled} onClick={onCancel}>取消</button>
      </div>
    </div>
  );
}

function WorkerRow({
  worker,
  runId,
  selectedKey,
  allowStop,
  allowHandoff,
  menuOpen,
  onToggleMenu,
  onHandoff,
  busyKey,
  remoteDeviceName,
  onOpen,
  onStop,
  onAnswer,
  permissionDetail,
  requestFor,
  onOpenWaitingRequest,
  children,
  onPeek,
  onPin,
}: {
  worker: CliTeamWorkerView;
  runId: string;
  selectedKey: CliSessionKey;
  allowStop: boolean;
  allowHandoff?: boolean;
  menuOpen?: boolean;
  onToggleMenu?(workerId: string | null): void;
  onHandoff?(worker: CliTeamWorkerView): void;
  busyKey: string | null;
  remoteDeviceName?: string;
  onOpen(key: CliSessionKey): void;
  onStop(runId: string, name: string): void;
  permissionDetail?: TeamPanelProps["permissionDetail"];
  requestFor?: TeamPanelProps["requestFor"];
  onOpenWaitingRequest?: TeamPanelProps["onOpenWaitingRequest"];
  onAnswer?(key: CliSessionKey, id: string, decision: CliAnswerDecision): void;
  children?: ReactNode;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  const phone = usePhoneWidth();
  const stopText = formatTeamStopReason(worker.stop);
  const handed = Boolean(worker.handedTo);
  const tone = handed
    ? "stopped"
    : stopText
      ? (worker.phase === "needs_decision" ? "waiting" : "failed")
      : workerTone(worker.status);
  const ctx = contextPercent(worker);
  const stats = formatWorkerStats(worker.stats);
  const completed = worker.status === "reported" && (!worker.phase || worker.phase === "accepted");
  const canStop = allowStop && !handed && (isWorkerLive(worker.status) || completed);
  const stopping = busyKey === `stop:${runId}:${worker.name}`;
  const permLabel = cliPermissionLabel(worker.engine, worker.permissions);
  const reason = !handed ? (stopText ?? (worker.status === "failed" ? failedReason(worker) : null)) : null;
  const canHandOffNow = Boolean(allowHandoff && !handed && worker.canHandoff === true && onHandoff);
  const showPrimaryHandoff = canHandOffNow && Boolean(stopText || worker.status === "failed" || worker.status === "stopped");
  const showMoreHandoff = canHandOffNow && !showPrimaryHandoff;
  const statusLabel = handed
    ? `已交给 ${worker.handedTo}`
    : stopText
      ? (worker.phase === "needs_decision" ? "待裁决" : worker.status === "failed" ? TEAM_WORKER_STATUS_LABEL.failed : "已停下")
      : (worker.takenFrom && worker.status === "starting" ? "接手中" : undefined)
        ?? (isWorkerWorking(worker.status) || worker.status === "reported" ? reviewState(worker)?.label : undefined)
        ?? (worker.takenFrom && isWorkerWorking(worker.status) ? "接手中" : undefined)
        ?? TEAM_WORKER_STATUS_LABEL[worker.status];
  const { pendingRequest, sessionKey } = worker;
  const liveRequest = sessionKey && pendingRequest ? requestFor?.(sessionKey, pendingRequest.id) : undefined;
  const detail = sessionKey && pendingRequest?.kind === "permission" ? (liveRequest?.detail?.trim() || permissionDetail?.(sessionKey, pendingRequest.id)) : undefined;
  const permResult = pendingRequest?.kind === "permission"
    ? permissionRequestResult(
        liveRequest ?? {
          tool: pendingRequest.tool ?? "",
          summary: pendingRequest.summary ?? "",
          detail,
          engine: worker.engine,
        },
      )
    : "full";
  const incompletePerm = permResult !== "full";
  const summary = pendingRequest?.trust ? "等你确认目录信任" : pendingRequest?.summary || pendingRequest?.tool;
  return (
    <div
      className="na-team-worker-item"
      data-active={worker.sessionKey === selectedKey ? "1" : undefined}
      data-tone={tone}
      data-handed={handed ? "1" : undefined}
    >
      <button
        type="button"
        className="na-team-worker-open"
        disabled={!worker.sessionKey}
        onClick={() => { if (worker.sessionKey) onOpen(worker.sessionKey); }}
      >
        <span className="na-team-worker-avatar">
          <span className={`na-engine ${worker.engine}`} data-tone={tone}>
            <HarnessMark agentId={worker.engine} size="sm" />
          </span>
        </span>
        <span className="na-team-worker-body">
          <span className="na-team-worker-top">
            <strong title={worker.title}>{worker.title}</strong>
            <span className="na-team-status" data-tone={tone}>{statusLabel}</span>
          </span>
          <span className="na-team-worker-meta">
            {worker.role ? <><span>{worker.role}</span><span className="na-team-meta-sep" aria-hidden="true">·</span></> : null}
            <span className={worker.permissions === "readonly" ? "na-team-perm-readonly" : undefined}>{permLabel}</span>
            <span className="na-team-meta-sep" aria-hidden="true">·</span>
            <code>{worker.name}</code>
            {worker.takenFrom ? <><span className="na-team-meta-sep" aria-hidden="true">·</span><span>接手自 {worker.takenFrom}</span></> : null}
            {remoteDeviceName ? <><span className="na-team-meta-sep" aria-hidden="true">·</span><span className="na-team-worker-device" title={remoteDeviceName}>{remoteDeviceName}</span></> : null}
            {worker.findingsCount && !worker.phase ? <><span className="na-team-meta-sep" aria-hidden="true">·</span><span>{worker.findingsCount} 个问题</span></> : null}
            {ctx ? <><span className="na-team-meta-sep" aria-hidden="true">·</span><span>{ctx}</span></> : null}
          </span>
          {stats ? <span className="na-team-worker-meta">{stats}</span> : null}
          {reason ? (
            <span className="na-team-worker-reason" title={reason}>{reason}</span>
          ) : null}
        </span>
      </button>
      <div className="na-team-worker-slot">
        {worker.sessionKey && onPeek ? (
          <button
            type="button"
            className="na-team-worker-action"
            aria-label="速览"
            title="速览"
            onClick={(event) => onPeek(worker.sessionKey!, event.currentTarget)}
          >
            <Eye size={13} aria-hidden="true" />
          </button>
        ) : null}
        {worker.sessionKey && onPin ? (
          <button
            type="button"
            className="na-team-worker-action"
            aria-label="在右侧打开"
            title="在右侧打开"
            onClick={() => onPin(worker.sessionKey!)}
          >
            <PanelRight size={13} aria-hidden="true" />
          </button>
        ) : null}
        {showMoreHandoff ? (
          <div className="na-team-more-wrap">
            <button
              type="button"
              className="na-team-worker-action"
              aria-label={`${worker.name} 更多操作`}
              title="更多操作"
              aria-haspopup="menu"
              aria-expanded={Boolean(menuOpen)}
              onClick={() => onToggleMenu?.(menuOpen ? null : worker.id)}
            >
              <MoreHorizontal size={14} aria-hidden="true" />
            </button>
            {menuOpen ? (
              <div className="na-team-row-menu" role="menu">
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    onToggleMenu?.(null);
                    onHandoff!(worker);
                  }}
                >
                  换人接手
                </button>
              </div>
            ) : null}
          </div>
        ) : null}
        {canStop ? (
          <button
            type="button"
            className="na-team-worker-stop"
            disabled={!!busyKey}
            aria-label={`停止 ${worker.title}`}
            title={stopping ? "停止中…" : "停止工人"}
            onClick={() => onStop(runId, worker.name)}
          >
            <Square size={11} fill="currentColor" aria-hidden="true" />
          </button>
        ) : worker.sessionKey && !showMoreHandoff ? (
          <ChevronRight size={14} className="na-team-worker-chevron" aria-hidden="true" />
        ) : null}
      </div>
      {showPrimaryHandoff ? (
        <div className="na-team-worker-handoff">
          <button
            type="button"
            className="na-team-handoff-btn"
            disabled={!!busyKey}
            onClick={() => onHandoff!(worker)}
          >
            换人接手
          </button>
        </div>
      ) : null}
      <ReviewIssues member={worker}/>
      {pendingRequest && sessionKey ? (
        <div className="na-team-approval">
          <div className="na-team-worker-top">
            <strong title={pendingRequest.summary}>{summary}</strong>
            <button
              type="button"
              className="text-button"
              onClick={(event) => {
                if (phone && (pendingRequest.kind === "permission" || pendingRequest.kind === "question") && onOpenWaitingRequest) {
                  onOpenWaitingRequest(liveRequest ?? { ...pendingRequest, key: sessionKey }, event.currentTarget);
                } else {
                  onOpen(sessionKey);
                }
              }}
            >
              去处理
            </button>
          </div>
          {!phone && detail && onAnswer ? (
            <details key={pendingRequest.id}>
              <summary>查看详情</summary>
              <pre className="tb-approval-detail">{detail}</pre>
              {!incompletePerm ? (
                <button type="button" className="text-button" disabled={!!busyKey} onClick={() => onAnswer(sessionKey, pendingRequest.id, "allow")}>允许</button>
              ) : null}
              <button type="button" className="text-button" disabled={!!busyKey} onClick={() => onAnswer(sessionKey, pendingRequest.id, "deny")}>拒绝</button>
            </details>
          ) : null}
        </div>
      ) : null}
      {children}
    </div>
  );
}

function HistoryRunItem({
  run,
  workers,
  selectedKey,
  busyKey,
  deviceById,
  fallbackLeadDeviceId,
  onOpenSession,
  onPeek,
  onPin,
}: {
  run: CliTeamRunView;
  workers: readonly CliTeamWorkerView[];
  selectedKey: CliSessionKey;
  busyKey: string | null;
  deviceById: ReadonlyMap<string, Pick<CliDeviceView, "id" | "name">>;
  fallbackLeadDeviceId?: string;
  onOpenSession(key: CliSessionKey): void;
  onPeek?(key: CliSessionKey, anchor: HTMLElement): void;
  onPin?(key: CliSessionKey): void;
}) {
  return (
    <details className="na-team-history-run">
      <summary className="na-team-history-run-head">
        <ChevronRight size={13} className="na-team-history-run-chevron" aria-hidden="true" />
        <strong title={run.title}>{run.title}</strong>
        <small className="na-team-history-run-count">{workers.length} 人</small>
        <span className="na-team-status" data-tone={run.status === "finished" ? "reported" : "stopped"}>
          {TEAM_RUN_STATUS_LABEL[run.status]}
        </span>
      </summary>
      <div className="na-team-history-run-body">
        {run.summary ? (() => {
          const brief = buildTeamReportBrief({ body: run.summary, outcome: run.status === "cancelled" ? "failed" : "succeeded" }).brief;
          return brief ? <p className="na-team-history-summary" title={brief}>{brief}</p> : null;
        })() : null}
        <div className="na-team-worker-list">
          {workers.map((worker) => (
            <WorkerRow
              key={worker.id}
              worker={worker}
              runId={run.id}
              selectedKey={selectedKey}
              allowStop={false}
              busyKey={busyKey}
              remoteDeviceName={remoteWorkerDeviceLabel(worker, run.leadKey, deviceById, fallbackLeadDeviceId)}
              onOpen={onOpenSession}
              onStop={() => undefined}
              onPeek={onPeek}
              onPin={onPin}
            />
          ))}
        </div>
      </div>
    </details>
  );
}

export function TeamPanel({
  runs,
  selectedKey,
  onOpenSession,
  onPause,
  onResume,
  onCancel,
  onStopWorker,
  onRetryWorker,
  onHandoffDone,
  onAnswer,
  permissionDetail,
  requestFor,
  onOpenWaitingRequest,
  device,
  devices,
  onPeek: peekProp,
  onPin: pinProp,
}: TeamPanelProps) {
  // inside the Agent workspace the panel gets peek / open-on-the-right from context unless given explicitly
  const actions = useCliSessionActions();
  const onPeek = peekProp ?? actions?.openPeek;
  const onPin = pinProp ?? actions?.pin;
  const deviceById = useMemo(() => {
    const map = new Map<string, CliDeviceView>();
    for (const entry of devices ?? []) map.set(entry.id, entry);
    if (device && !map.has(device.id)) map.set(device.id, device);
    return map;
  }, [devices, device]);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [picker, setPicker] = useState<{ workerId: string; deviceId: string; enabledEngines: CliEngine[] } | null>(null);
  const [handoffTarget, setHandoffTarget] = useState<WorkerHandoffTarget | null>(null);
  const [menuWorkerId, setMenuWorkerId] = useState<string | null>(null);
  const panelRef = useRef<HTMLElement>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!menuWorkerId) return;
    const onPointerDown = (event: MouseEvent) => {
      if (panelRef.current && !panelRef.current.contains(event.target as Node)) {
        setMenuWorkerId(null);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMenuWorkerId(null);
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [menuWorkerId]);

  const activeRun = runs.find((run) => isRunLive(run.status));
  const activeSupportsHandoff = activeRun ? runSupportsHandoff(activeRun) : false;
  const liveStateRef = useRef({ activeRun, deviceById });
  liveStateRef.current = { activeRun, deviceById };
  const activeWorkers = activeRun ? panelWorkers(activeRun.workers) : [];
  const historyRuns = runs
    .filter((run) => run.id !== activeRun?.id)
    .map((run) => ({ run, workers: panelWorkers(run.workers) }))
    .filter((entry) => entry.workers.length > 0);

  async function runAction(key: string, fn: () => Promise<void>) {
    setBusyKey(key);
    setError("");
    try {
      await fn();
      setConfirmCancel(false);
    } catch (cause) {
      setError(userErrorText(cause, "操作失败"));
    } finally {
      setBusyKey(null);
    }
  }

  function retryControls(worker: CliTeamWorkerView) {
    // New Core merges retry / switch-engine retry into "换人接手"; keep legacy controls only for older Cores.
    if (activeSupportsHandoff || !onRetryWorker || worker.status !== "failed" || activeRun?.status !== "active") return null;
    const retry = (options?: CliTeamRetryOptions) => void runAction(`retry:${worker.id}`, async () => {
      if (options) {
        const live = resolveWorkerRetryOptions(worker, deviceById, picker?.enabledEngines ?? []);
        const deviceChanged = Boolean(picker && live.deviceId && live.deviceId !== picker.deviceId);
        const blocker = deviceChanged ? "目标电脑已变化" : live.blocker;
        if (blocker) throw new Error(blocker);
        if (options.engine && !live.engines.includes(options.engine)) {
          throw new Error("没有可用的协作引擎");
        }
      }
      await onRetryWorker(worker.runId, worker.name, options);
      setPicker(null);
    });
    if (picker?.workerId === worker.id) {
      const live = resolveWorkerRetryOptions(worker, deviceById, picker.enabledEngines);
      const deviceChanged = Boolean(live.deviceId && live.deviceId !== picker.deviceId);
      const blocker = deviceChanged ? "目标电脑已变化" : live.blocker;
      return (
        <RetryPicker
          key={`${worker.id}:${picker.deviceId}`}
          engines={blocker ? [] : live.engines}
          device={blocker ? undefined : live.device}
          blocker={blocker}
          disabled={!!busyKey}
          onRetry={retry}
          onCancel={() => setPicker(null)}
        />
      );
    }
    const choose = () => void runAction(`engines:${worker.id}`, async () => {
      const initialTarget = resolveWorkerRetryTarget(worker, deviceById);
      if (initialTarget.blocker || !initialTarget.deviceId) throw new Error(initialTarget.blocker ?? "目标电脑未知");
      const settings = await fetchTeamSettings();
      const { activeRun: liveRun, deviceById: liveDevices } = liveStateRef.current;
      const liveWorker = liveRun?.id === worker.runId && liveRun.status === "active"
        ? liveRun.workers.find((entry) => entry.id === worker.id)
        : undefined;
      if (!liveWorker || liveWorker.status !== "failed") return;
      const live = resolveWorkerRetryOptions(liveWorker, liveDevices, settings.enabledEngines);
      if (live.deviceId && live.deviceId !== initialTarget.deviceId) {
        throw new Error("目标电脑已变化");
      }
      if (live.blocker || !live.deviceId) throw new Error(live.blocker ?? "没有可用的协作引擎");
      setPicker({ workerId: liveWorker.id, deviceId: live.deviceId, enabledEngines: settings.enabledEngines });
    });
    return (
      <div className="na-team-worker-meta">
        <button type="button" className="text-button" disabled={!!busyKey} onClick={() => retry()}>重试</button>
        <button type="button" className="text-button" disabled={!!busyKey} onClick={choose}>换引擎重试</button>
      </div>
    );
  }

  return (
    <aside className="na-info" aria-label="协作概览" ref={panelRef}>
      <section className="na-team-panel">
        {activeRun ? (
          <>
            <header className="na-team-panel-head">
              <div className="na-team-panel-title">
                <strong title={activeRun.title}>{activeRun.title}</strong>
              </div>
              <span className="na-team-status" data-tone={activeRun.status === "paused" ? "paused" : "running"}>
                {TEAM_RUN_STATUS_LABEL[activeRun.status]}
              </span>
            </header>

            {activeRun.limitHit ? (
              <div className="na-team-panel-alert" role="status">
                <AlertTriangle size={14} aria-hidden="true" />
                <span>{activeRun.limitHit}</span>
              </div>
            ) : null}

            {activeRun.heldCount ? (
              <div className="na-team-panel-alert" role="status">
                <AlertTriangle size={14} aria-hidden="true" />
                <span>{activeRun.heldCount} 条协作消息待投递</span>
              </div>
            ) : null}

            {error ? <div className="na-team-panel-error" role="alert">{error}</div> : null}

            <div className="na-team-worker-list">
              {activeWorkers.map((worker) => (
                <WorkerRow
                  key={worker.id}
                  worker={worker}
                  runId={activeRun.id}
                  selectedKey={selectedKey}
                  allowStop
                  allowHandoff={isRunLive(activeRun.status)}
                  menuOpen={menuWorkerId === worker.id}
                  onToggleMenu={setMenuWorkerId}
                  onHandoff={(target) => {
                    setMenuWorkerId(null);
                    setHandoffTarget({
                      runId: target.runId,
                      workerName: target.name,
                      engine: target.engine,
                      title: target.title,
                      stop: target.stop,
                    });
                  }}
                  busyKey={busyKey}
                  remoteDeviceName={remoteWorkerDeviceLabel(worker, activeRun.leadKey, deviceById, device?.id)}
                  onOpen={onOpenSession}
                  onStop={(runId, name) => void runAction(`stop:${runId}:${name}`, () => onStopWorker(runId, name))}
                  permissionDetail={permissionDetail}
                  requestFor={requestFor}
                  onOpenWaitingRequest={onOpenWaitingRequest}
                  onAnswer={onAnswer && ((key, id, decision) => void runAction(`answer:${id}`, () => onAnswer(key, id, decision)))}
                  onPeek={onPeek}
                  onPin={onPin}
                >
                  {retryControls(worker)}
                </WorkerRow>
              ))}
            </div>

            <footer className="na-team-panel-actions" data-confirm={confirmCancel ? "1" : undefined}>
              {confirmCancel ? (
                <>
                  <span className="na-team-confirm-copy">结束当前协作？</span>
                  <button type="button" disabled={!!busyKey} onClick={() => setConfirmCancel(false)}>取消</button>
                  <button
                    type="button"
                    className="is-danger-confirm"
                    disabled={!!busyKey}
                    onClick={() => void runAction(`cancel:${activeRun.id}`, () => onCancel(activeRun.id))}
                  >
                    {busyKey === `cancel:${activeRun.id}` ? "结束中…" : "确认结束"}
                  </button>
                </>
              ) : (
                <>
                  {activeRun.status === "paused" ? (
                    <button
                      type="button"
                      disabled={!!busyKey}
                      onClick={() => void runAction(`resume:${activeRun.id}`, () => onResume(activeRun.id))}
                    >
                      <Play size={13} />
                      {busyKey === `resume:${activeRun.id}` ? "恢复中…" : "恢复协作"}
                    </button>
                  ) : (
                    <button
                      type="button"
                      disabled={!!busyKey}
                      onClick={() => void runAction(`pause:${activeRun.id}`, () => onPause(activeRun.id))}
                    >
                      <Pause size={13} />
                      {busyKey === `pause:${activeRun.id}` ? "暂停中…" : "暂停协作"}
                    </button>
                  )}
                  <button
                    type="button"
                    className="is-danger"
                    disabled={!!busyKey}
                    onClick={() => setConfirmCancel(true)}
                  >
                    <XCircle size={13} />
                    结束协作
                  </button>
                </>
              )}
            </footer>
          </>
        ) : (
          <header className="na-team-panel-head">
            <div className="na-team-panel-title">
              <strong>历史协作</strong>
              <small>共 {historyRuns.length} 次</small>
            </div>
          </header>
        )}

        {historyRuns.length ? (
          activeRun ? (
            <details className="na-team-history-block">
              <summary>
                <span>历史协作</span>
                <small>{historyRuns.length} 次</small>
                <ChevronDown size={13} />
              </summary>
              <div className="na-team-history-runs">
                {historyRuns.map(({ run, workers }) => (
                  <HistoryRunItem
                    key={run.id}
                    run={run}
                    workers={workers}
                    selectedKey={selectedKey}
                    busyKey={busyKey}
                    deviceById={deviceById}
                    fallbackLeadDeviceId={device?.id}
                    onOpenSession={onOpenSession}
                    onPeek={onPeek}
                    onPin={onPin}
                  />
                ))}
              </div>
            </details>
          ) : (
            <div className="na-team-history-runs">
              {historyRuns.map(({ run, workers }) => (
                <HistoryRunItem
                  key={run.id}
                  run={run}
                  workers={workers}
                  selectedKey={selectedKey}
                  busyKey={busyKey}
                  deviceById={deviceById}
                  fallbackLeadDeviceId={device?.id}
                  onOpenSession={onOpenSession}
                  onPeek={onPeek}
                  onPin={onPin}
                />
              ))}
            </div>
          )
        ) : null}
      </section>
      {handoffTarget ? (
        <WorkerHandoffDialog
          target={handoffTarget}
          onClose={() => setHandoffTarget(null)}
          onSuccess={async () => {
            await onHandoffDone?.();
          }}
        />
      ) : null}
    </aside>
  );
}
