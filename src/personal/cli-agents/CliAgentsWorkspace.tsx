// "Agent 会话": the coding-agent sessions of the user's computers, with a live
// terminal and a conversation view. Full page like the todo workspace; the
// sidebar and overlay come from AgentDesktop.
import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type MutableRefObject, type ReactNode } from "react";
import { ArrowLeft, ListTree, PanelLeftOpen, PanelRightClose, Pin, MessageSquare, Plus, X, FileText, CodeXml } from "lucide-react";
import { ExecutionDock } from "./ExecutionDetails";
import { WorkbenchProvider, useReview } from "./WorkbenchReview";
import { useWorkspaceTelemetry } from "./composer-telemetry";
import { type CliAnswerDecision, type CliAttentionView, type CliDeviceView, type CliForkPoint, type CliLaunchOptions, type CliRequestView, type CliSessionKey, type CliSessionView } from "../../../shared/cli-agents";
import type { CliBoardWaitingItem } from "../../../shared/cli-board";
import { desktop } from "../api";
import { ConfirmDialog } from "../ui/Dialog";
import { closeAbovePeek, closeTopLayer, type BackStep } from "../android-back";
import { PlushTabMark } from "../components/WorkspaceTabs";
import { WorkspaceFrame } from "../components/WorkspaceFrame";
import { CliApiError, cancelDispatch, cliErrorText, hideSession, hideSessions, markSeen, materializeHandoff, switchSessionAccount } from "./api";
import { AccountManagerDialog } from "./AccountManagerDialog";
import type { CliBotChoice } from "./ForkDialog";
import { NewSessionComposer, type NewSessionForm } from "./NewSessionComposer";
import { apiDirectorySource } from "./directory-source";
import { isLaunchKey, launchRow, launchStatus, useLaunches } from "./use-launches";
import { newRequests, newlyWaiting, notifyRequest, notifyWaiting, sessionStates } from "./notifications";
import { cardState, pendingCounts, pendingViews } from "./requests";
import {
  buildLiveBoardWaiting,
  formatRequestWaitingLine,
  liveWaitingFeedSignature,
  type LiveWorkbenchEntry,
} from "./waiting-queue";
import type { LiveAgentWaitingFeed } from "./use-waiting-queue";
import { forkParentKey, groupSessions, isChildSession, listTitle, projectOf, recentCwds, sessionStatusLabel, sessionTitle, sessionTone } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";
import { localCacheScope } from "../local-content-cache";
import { isEnvironmentIdle, registerBusySource, retainIdleGate, runInPrefetchSlot, sleepWithSignal } from "../idle-gate";
import { useSeen, useWorkbench } from "./use-workbench";
import { prefetchHotSession, selectHotSessions } from "./transcript-cache";
import type { WorkbenchActions, WorkbenchMeta } from "./SessionList";
import { useEventCallback } from "../use-event-callback";
import { archiveWorkbenchSession, branchSession, deleteWorkbenchSession, renameWorkbenchSession, startSession, type WorkbenchRef } from "./api";
import { TimelinePane } from "./timeline/TimelinePane";
import type { RowName } from "./timeline/timeline-model";
import { SessionList } from "./SessionList";
import { Composer, hasComposerDraft, transferComposerDraft, type ComposerProps } from "./Composer";
import type { AttachmentPreview } from "./composer-additions";
import { EchoMessage } from "./TranscriptView";
import { useSideChats } from "./use-side-chats";
import { SessionPane, TeamDevicesContext, TeamLiveRunsContext, type SessionPaneProps } from "./SessionPane";
import { SessionPeek } from "./SessionPeek";
import { CliSessionActionsContext, type CliSessionActions } from "./session-actions";
import { TaskBoard } from "./TaskBoard";
import { SupervisionPanel } from "./SupervisionPanel";
import { FileTab } from "./FileTab";
import { activeWorkingWorkers, isRunLive, teamSessionTitle, type CliTeamRunView, type CliTeamWorkerView, type TeamWorkerBinding } from "./team";
import { CliFileOpenContext, useLocalDeviceId, type CliOpenFile } from "./file-open";
import { resolveFileRef } from "../../../shared/cli-files";
import { CliStream } from "./stream";
import { usePendingRequestKeys } from "./use-requests";
import type { PastedTextCard } from "../paste-cards";
import { PastedTextPreviewPane } from "../components/PastedTextCards";
import { pageMove } from "../ui/page-move";
import { syncPhoneChrome } from "../ui/phone-chrome";
import { releaseRow } from "../ui/list-motion";
import { useAgentActivity, type AgentActivity } from "./phone-activity";

const SELECTED_KEY = "nexbot.cliSelected";
const SIDE_WIDTH_KEY = "nexagent.sideWidth";
/** The right panel and the conversation never get narrower than these while dragging. */
const SIDE_MIN = 320, CONVERSATION_MIN = 360;
const PIN_MIN_WIDTH = 1024, SPACE_PEEK_MIN_WIDTH = 721;
const EMPTY_LISTED: CliSessionView[] = [];
const EMPTY_GROUPS: ReturnType<typeof groupSessions> = [];
const EMPTY_TIMELINE_NAMES = new Map<CliSessionKey, RowName>();
const EMPTY_PENDING = new Map<CliSessionKey, number>();

export function sameAttentionView(a: CliAttentionView | undefined, b: CliAttentionView | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  if (a.key !== b.key || a.phase !== b.phase || a.rank !== b.rank || a.counted !== b.counted
    || a.since !== b.since || a.pendingResult !== b.pendingResult || a.error !== b.error) return false;
  const da = a.dispatch, db = b.dispatch;
  if (da === db) return true;
  if (!da || !db) return false;
  return da.id === db.id && da.botId === db.botId && da.title === db.title
    && da.status === db.status && da.reworkCount === db.reworkCount && da.question === db.question
    && da.doneWhen.length === db.doneWhen.length && da.doneWhen.every((item, i) => item === db.doneWhen[i]);
}

function stripWorkerLiveStats(worker: CliTeamWorkerView): CliTeamWorkerView {
  const { context: _context, stats: _stats, ...rest } = worker;
  return { ...rest, updatedAt: 0 };
}

/** Strips volatile live stats (`context`/`stats`/`updatedAt`) from team runs while keeping all run header
 * alerts (`status`, `limitHit`, `heldCount`, empty-worker active runs) and worker permissions/dispatch fields. */
export function projectTeamRunsForPane(runs: readonly CliTeamRunView[] | undefined): CliTeamRunView[] | undefined {
  if (!runs?.length) return undefined;
  return runs.map((run) => ({
    ...run,
    workers: run.workers.map(stripWorkerLiveStats),
    updatedAt: 0,
  }));
}

export function projectWorkerBindingForPane(binding: TeamWorkerBinding | undefined): TeamWorkerBinding | undefined {
  if (!binding) return undefined;
  const projectedRun = projectTeamRunsForPane([binding.run])![0]!;
  return {
    run: projectedRun,
    worker: stripWorkerLiveStats(binding.worker),
    isActiveRun: binding.isActiveRun,
    inPrimaryGroup: binding.inPrimaryGroup,
  };
}

function teamProjectionKey(value: unknown): string {
  return value === undefined ? "" : JSON.stringify(value);
}

interface SelectedSessionPaneHostProps {
  notificationNonce?: number;
  paneSession: CliSessionView;
  rawPaneAttention: CliAttentionView | undefined;
  selectedDevice: CliDeviceView | undefined;
  selectedWorker: TeamWorkerBinding | undefined;
  selectedTeamRuns: readonly CliTeamRunView[] | undefined;
  leadTitle: string | undefined;
  meta: WorkbenchMeta | undefined;
  title: string | undefined;
  bots: SessionPaneProps["bots"];
  onOpenBot: SessionPaneProps["onOpenBot"];
  onCancelDispatch: SessionPaneProps["onCancelDispatch"];
  reportDraft: boolean;
  review: boolean;
  launching: ReturnType<typeof useLaunches>["launches"][number] | null | undefined;
  statusConnected: boolean;
  waitingSynced: boolean;
  retryWaiting?: () => void;
  dark: boolean;
  paneVisible: boolean;
  transcriptPaneVisible: boolean;
  canSidePane: boolean;
  canBranchReply: boolean;
  canOpenFloat: boolean;
  collapsedTabId: string | undefined;
  sideCount: number;
  stream: SessionPaneProps["stream"];
  requests: SessionPaneProps["requests"];
  answerError: string | undefined;
  now: number;
  echo: SessionPaneProps["echo"];
  onEchoSettled: SessionPaneProps["onEchoSettled"];
  onBack: SessionPaneProps["onBack"];
  backLabel: string | undefined;
  back: SessionPaneProps["back"];
  onSelectSession: SessionPaneProps["onSelectSession"];
  onTeamPause: SessionPaneProps["onTeamPause"];
  onTeamResume: SessionPaneProps["onTeamResume"];
  onTeamCancel: SessionPaneProps["onTeamCancel"];
  onTeamStopWorker: SessionPaneProps["onTeamStopWorker"];
  onTeamRetryWorker: SessionPaneProps["onTeamRetryWorker"];
  onTeamAnswer: SessionPaneProps["onTeamAnswer"];
  permissionDetail: SessionPaneProps["permissionDetail"];
  requestFor: SessionPaneProps["requestFor"];
  onOpenWaitingRequest: SessionPaneProps["onOpenWaitingRequest"];
  workspaceTelemetry: SessionPaneProps["workspaceTelemetry"];
  autoFocusComposer: boolean;
  onInspectPaste: SessionPaneProps["onInspectPaste"];
  sessionsByKeyRef: MutableRefObject<Map<CliSessionKey, CliSessionView>>;
  handlers: {
    replaceSelection(previous: CliSessionKey, next: CliSessionKey): void;
    handleSwitchAccount(session: CliSessionView, accountId: string): Promise<void>;
    openManageAccounts(deviceId: string): void;
    openSide(session: CliSessionView, quote?: string, message?: string): Promise<void>;
    restoreSide(tabId: string): void;
    openFloat?: (key: CliSessionKey) => Promise<void>;
    answer(key: CliSessionKey, id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean): Promise<void>;
    clearAnswerError(key: CliSessionKey): void;
    dismissRequests(key: CliSessionKey, ids: string[]): void;
    forkCliSession(session: CliSessionView, at?: CliForkPoint): Promise<void>;
    retryLaunch(id: string): void;
    dismissLaunch(id: string, target: CliSessionKey | null): void;
    setActionError(message: string): void;
  };
}

function SelectedSessionPaneHost(props: SelectedSessionPaneHostProps) {
  const {
    paneSession, rawPaneAttention, selectedDevice, selectedWorker, selectedTeamRuns,
    leadTitle, meta, title, bots, onOpenBot, onCancelDispatch, reportDraft, review,
    launching, statusConnected, dark, paneVisible, transcriptPaneVisible, canSidePane,
    canBranchReply, canOpenFloat, collapsedTabId, sideCount, stream, requests, answerError, now,
    echo, onEchoSettled, onBack, backLabel, back, onSelectSession, onTeamPause,
    onTeamResume, onTeamCancel, onTeamStopWorker, onTeamRetryWorker, onTeamAnswer,
    permissionDetail, requestFor, onOpenWaitingRequest, workspaceTelemetry, autoFocusComposer,
    onInspectPaste, sessionsByKeyRef, handlers,
  } = props;

  const paneKey = paneSession.key;
  const requestTargetKey = launching?.target ?? paneKey;
  const paneSessionRef = useRef(paneSession);
  paneSessionRef.current = paneSession;
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;
  const onEchoSettledRef = useRef(onEchoSettled);
  onEchoSettledRef.current = onEchoSettled;

  // Value-stabilize attention projection for SessionPane independently of raw `useSeen`.
  const stableAttentionRef = useRef<CliAttentionView | undefined>(rawPaneAttention);
  if (!sameAttentionView(stableAttentionRef.current, rawPaneAttention)) {
    stableAttentionRef.current = rawPaneAttention;
  }
  const paneAttention = stableAttentionRef.current;

  // Strip volatile live team stats (`elapsedMs`/`tokens`/`context`) so lead/worker panes
  // do not re-render or rebuild TranscriptView while TeamPanel is closed.
  const projectedRunsNext = useMemo(() => projectTeamRunsForPane(selectedTeamRuns), [selectedTeamRuns]);
  const stableRunsRef = useRef<{ sig: string; value: CliTeamRunView[] | undefined }>({ sig: "", value: undefined });
  const runsSig = teamProjectionKey(projectedRunsNext);
  if (stableRunsRef.current.sig !== runsSig) {
    stableRunsRef.current = { sig: runsSig, value: projectedRunsNext };
  }
  const stableTeamRuns = stableRunsRef.current.value;

  const projectedWorkerNext = useMemo(() => projectWorkerBindingForPane(selectedWorker), [selectedWorker]);
  const stableWorkerRef = useRef<{ sig: string; value: TeamWorkerBinding | undefined }>({ sig: "", value: undefined });
  const workerSig = teamProjectionKey(projectedWorkerNext);
  if (stableWorkerRef.current.sig !== workerSig) {
    stableWorkerRef.current = { sig: workerSig, value: projectedWorkerNext };
  }
  const stableWorker = stableWorkerRef.current.value;

  const terminalProp = useMemo(
    () => ({ connected: statusConnected, dark, visible: paneVisible }),
    [statusConnected, dark, paneVisible],
  );

  // Every async callback binds the exact source `paneKey` / `requestTargetKey` (never `selectedKeyRef`),
  // guarding async completion if the user navigated to another session mid-flight.
  const latestSourceSession = useCallback(
    () => sessionsByKeyRef.current.get(paneKey) ?? paneSessionRef.current,
    [paneKey, sessionsByKeyRef],
  );

  const canSwitchAccount = !review && !launching && !isLaunchKey(paneKey) && Boolean(selectedDevice?.cliAgents?.features?.includes("accounts"));
  const handleSwitchAccount = useCallback(
    (accountId: string) => { void handlersRef.current.handleSwitchAccount(latestSourceSession(), accountId); },
    [latestSourceSession],
  );
  const selectedDeviceId = selectedDevice?.id;
  const canManageAccounts = !review && Boolean(selectedDeviceId && selectedDevice?.cliAgents?.features?.includes("accounts"));
  const handleManageAccounts = useCallback(
    () => { if (selectedDeviceId) handlersRef.current.openManageAccounts(selectedDeviceId); },
    [selectedDeviceId],
  );
  const handleTerminalOpen = useCallback(async (launchOptions?: CliLaunchOptions) => {
    try {
      const res = await materializeHandoff(paneKey, launchOptions);
      if (res.key !== paneKey) {
        transferComposerDraft(paneKey, res.key);
        handlersRef.current.replaceSelection(paneKey, res.key);
      }
      return res;
    } catch (cause) {
      handlersRef.current.setActionError(cliErrorText(cause, "启动新账号终端失败"));
    }
  }, [paneKey]);
  const handleSideOpen = useCallback(
    (q?: string, m?: string) => handlersRef.current.openSide(latestSourceSession(), q, m),
    [latestSourceSession],
  );
  const handleSideRestore = useCallback(
    () => { if (collapsedTabId) handlersRef.current.restoreSide(collapsedTabId); },
    [collapsedTabId],
  );
  const handleKeyChange = useCallback(
    (next: CliSessionKey) => handlersRef.current.replaceSelection(paneKey, next),
    [paneKey],
  );
  const handleOpenFloat = useCallback(() => {
    const fn = handlersRef.current.openFloat;
    if (!fn) return;
    void fn(paneKey).catch(() => handlersRef.current.setActionError("无法打开悬浮窗，请重新登录后再试"));
  }, [paneKey]);
  const handleAnswer = useCallback(
    (id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean) =>
      handlersRef.current.answer(requestTargetKey, id, decision, answers, always),
    [requestTargetKey],
  );
  const handleDismissAnswerError = useCallback(
    () => handlersRef.current.clearAnswerError(requestTargetKey),
    [requestTargetKey],
  );
  const handleDismissRequests = useCallback(
    (ids: string[]) => handlersRef.current.dismissRequests(requestTargetKey, ids),
    [requestTargetKey],
  );
  const handleBranchReply = useCallback(
    (itemId: string, turnId?: string) => handlersRef.current.forkCliSession(latestSourceSession(), { itemId, ...(turnId ? { turnId } : {}) }),
    [latestSourceSession],
  );
  const handleEchoSettled = useCallback(
    (key: CliSessionKey) => onEchoSettledRef.current?.(key),
    [],
  );

  const launchFailed = launching?.phase === "failed";
  const launchError = launching?.error ?? "没能启动";
  const launchId = launching?.id;
  const launchTarget = launching?.target ?? null;
  const startFailure = useMemo(() => {
    if (!launchFailed || !launchId) return undefined;
    return {
      error: launchError,
      onRetry: () => handlersRef.current.retryLaunch(launchId),
      onDismiss: () => handlersRef.current.dismissLaunch(launchId, launchTarget),
    };
  }, [launchFailed, launchError, launchId, launchTarget]);

  return (
    <SessionPane
      session={paneSession}
      notificationNonce={props.notificationNonce}
      attention={paneAttention}
      waitingSynced={props.waitingSynced}
      retryWaiting={props.retryWaiting}
      bots={bots}
      onOpenBot={onOpenBot}
      onCancelDispatch={onCancelDispatch}
      reportDraft={reportDraft}
      device={selectedDevice}
      activeAccountId={meta?.activeAccountId}
      hasPendingHandoff={meta?.hasPendingHandoff}
      onSwitchAccount={canSwitchAccount ? handleSwitchAccount : undefined}
      onManageAccounts={canManageAccounts ? handleManageAccounts : undefined}
      title={title}
      paneVisible={transcriptPaneVisible}
      terminal={terminalProp}
      onTerminalOpen={handleTerminalOpen}
      onSideOpen={canSidePane ? handleSideOpen : undefined}
      onSideRestore={collapsedTabId ? handleSideRestore : undefined}
      sideCount={sideCount}
      stream={stream}
      onKeyChange={handleKeyChange}
      onOpenFloat={canOpenFloat ? handleOpenFloat : undefined}
      onBack={onBack}
      backLabel={backLabel}
      back={back}
      requests={requests}
      now={now}
      onAnswer={handleAnswer}
      answerError={answerError}
      onDismissAnswerError={handleDismissAnswerError}
      onDismissRequests={handleDismissRequests}
      onBranchReply={canBranchReply ? handleBranchReply : undefined}
      features={selectedDevice?.cliAgents?.features}
      echo={echo}
      onEchoSettled={handleEchoSettled}
      status={launching ? launchStatus(launching) : undefined}
      startFailure={startFailure}
      teamRuns={stableTeamRuns}
      workerBinding={stableWorker}
      leadTitle={leadTitle}
      onSelectSession={onSelectSession}
      onTeamPause={onTeamPause}
      onTeamResume={onTeamResume}
      onTeamCancel={onTeamCancel}
      onTeamStopWorker={onTeamStopWorker}
      onTeamRetryWorker={onTeamRetryWorker}
      onTeamAnswer={onTeamAnswer}
      permissionDetail={permissionDetail}
      requestFor={requestFor}
      onOpenWaitingRequest={onOpenWaitingRequest}
      workspaceTelemetry={workspaceTelemetry}
      autoFocusComposer={autoFocusComposer}
      onInspectPaste={onInspectPaste}
    />
  );
}

export { CliSessionActionsContext, useCliSessionActions, type CliSessionActions } from "./session-actions";

function matchesMinWidth(minWidth: number): boolean {
  if (typeof window === "undefined") return false;
  if (typeof window.matchMedia === "function") {
    try {
      if (window.matchMedia(`(min-width: ${minWidth}px)`).matches === false) return false;
    } catch { /* fall through */ }
  }
  return window.innerWidth >= minWidth;
}

function useMinWidth(minWidth: number): boolean {
  const [matches, setMatches] = useState(() => matchesMinWidth(minWidth));
  useEffect(() => {
    const update = () => setMatches(matchesMinWidth(minWidth));
    const mq = typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia(`(min-width: ${minWidth}px)`)
      : null;
    mq?.addEventListener?.("change", update);
    window.addEventListener("resize", update);
    return () => {
      mq?.removeEventListener?.("change", update);
      window.removeEventListener("resize", update);
    };
  }, [minWidth]);
  return matches;
}

type Selection = CliSessionKey | "timeline" | "tasks" | null;
function readSelected(): Selection {
  try {
    const fromQuery = new URLSearchParams(location.search).get("select") as CliSessionKey | null;
    if (fromQuery) return fromQuery;
    return (localStorage.getItem(SELECTED_KEY) as CliSessionKey | null) || null;
  } catch { return null; }
}

function writeSelected(key: Selection): void {
  try {
    if (key) localStorage.setItem(SELECTED_KEY, key);
    else localStorage.removeItem(SELECTED_KEY);
  } catch { /* storage unavailable */ }
}

/** What the NexAgent sidebar shows in place of the contacts. */
export interface CliSidebarSlot { list: ReactNode; compactList?: ReactNode; onCreate(): void; }

export interface CliAgentsWorkspaceProps {
  /** a renderer puts the session list into the app sidebar; a plain node keeps the list in its own column */
  sidebar: ReactNode | ((slot: CliSidebarSlot) => ReactNode);
  /** false on narrow screens: the list keeps its own full-width view and the sidebar drawer leaves it out */
  sidebarList?: boolean;
  directoryFooter?: ReactNode;
  /** The phone shell owns the pane and tab bar together. Standalone workspaces use local navigation. */
  mobileNavigation?: readonly [view: "list" | "pane", select: (view: "list" | "pane") => void];
  overlay?: ReactNode;
  dark: boolean;
  collapsed: boolean;
  /** Optional legacy callback; top-level switching now lives in WorkspaceTabs. */
  onSwitchMode?(): void;
  onModelSettings?(): void;
  /** Opens Settings › Devices; shown on the empty state when no computer is connected. */
  onDeviceSettings?(): void;
  /** Opens usage statistics focused on a specific calendar date (YYYY-MM-DD). */
  onOpenStatsDate?(date: string): void;
  /** the user's assistants, for dispatch banners and attribution */
  bots?: readonly CliBotChoice[];
  onOpenBot?(botId: string): void;
  /** The app keeps the timeline entry off. Only an explicit preview can enable it. */
  canViewTimeline?: boolean;
  /** Settings content shown in the main pane while keeping the NexAgent sidebar mounted. */
  settingsView?: ReactNode;
  /** Compact read-only lock banner shown when membership is expired. */
  readOnlyBanner?: ReactNode;
  /** Leaves Settings when the user picks a NexAgent destination from the sidebar. */
  onExitSettings?(): void;
  /** Account/workspace scope for per-account persisted UI state (e.g. pinned sessions). */
  accountScope?: string;
  /** Keep directory state without mounting a second interactive workspace. */
  active?: boolean;
  /** Keep the stream open while hidden without applying the idle background grace timer. Defaults to `prefetch`. */
  keepAlive?: boolean;
  /** Allow background hot-session prefetch while hidden. */
  prefetch?: boolean;
  /** Optional session target to open immediately when navigating from another pane (e.g. a Bot chat notice). */
  openSession?: { key: CliSessionKey; nonce: number; fromNotification?: boolean } | null;
  stream?: CliStream;
  /** Optional handle letting the outer mobile top bar trigger 新建会话. */
  createRef?: MutableRefObject<(() => void) | null>;
  searchRef?: MutableRefObject<(() => void) | null>;
  /** Opens the shared mobile action sheet when tapping a waiting row in TaskBoard. */
  onOpenWaitingItem?(item: CliBoardWaitingItem, request: CliRequestView | undefined, opener: HTMLElement): void;
  /** Opens the shared mobile action sheet for a live permission request (e.g. from TeamPanel). */
  onOpenWaitingRequest?: SessionPaneProps["onOpenWaitingRequest"];
  /** Optional fallback waiting summary lines from the outer waiting queue (keeps list and tray in sync). */
  fallbackWaitingLines?: ReadonlyMap<CliSessionKey, string>;
  /** Publishes live WebSocket waiting state to the mobile shell (avoids HTTP fetches on Agent tab). */
  onLiveWaitingChange?(feed: LiveAgentWaitingFeed | null): void;
  onActivity?(activity: AgentActivity): void;
}

function SideDraftComposer(props: ComposerProps) {
  const [preview, setPreview] = useState<AttachmentPreview | null>(null);
  return <section className="na-side-blank">
    {preview && <div className="cli-transcript"><EchoMessage {...preview}/></div>}
    <Composer {...props} onUploadPreview={setPreview}/>
  </section>;
}

export const CliAgentsWorkspace = memo(function CliAgentsWorkspace(props: CliAgentsWorkspaceProps) {
  return <WorkbenchProvider><Workspace {...props}/></WorkbenchProvider>;
}, (prev, next) => prev.active === false && next.active === false && prev.stream === next.stream && prev.keepAlive === next.keepAlive && prev.prefetch === next.prefetch && prev.accountScope === next.accountScope && prev.mobileNavigation?.[0] === next.mobileNavigation?.[0]);
function Workspace({ active = true, prefetch = false, keepAlive = prefetch, accountScope, sidebar, sidebarList = true, directoryFooter, mobileNavigation, overlay, dark, collapsed, canViewTimeline = false, onModelSettings, onDeviceSettings, onOpenStatsDate, bots, onOpenBot, settingsView, readOnlyBanner, onExitSettings, openSession, stream: provided, createRef, searchRef, onOpenWaitingItem, onOpenWaitingRequest, fallbackWaitingLines, onLiveWaitingChange, onActivity }: CliAgentsWorkspaceProps) {
  const review=useReview();
  const workspaceTelemetry = useWorkspaceTelemetry(active && !review && !settingsView);
  const didSelect=useRef(false);
  const stream = useMemo(() => provided ?? new CliStream(), [provided]);
  const { devices, deviceNames, sessions, setSessions, loaded, serverLoaded, error, setError, status, reload, requests, tree, teams, attention: snapshot,
    paused, pauseBusy, togglePause, pendingRemoval, removeFromDirectory, actionError, setActionError } = useWorkbench(stream, active, keepAlive);
  const attention = review ? undefined : snapshot;
  const attentionRef = useRef(attention);
  attentionRef.current = attention;
  const [dispatchCancel, setDispatchCancel] = useState<{ id: string; title: string } | null>(null);
  const confirmCancelDispatch = useCallback((key: CliSessionKey, title: string) => {
    // The same session can get a different dispatch while the dialog is open.
    const dispatch = attentionRef.current?.byKey.get(key)?.dispatch;
    if (dispatch) setDispatchCancel({ id: dispatch.id, title });
  }, []);
  const runCancelDispatch = async (id: string) => {
    setDispatchCancel(null);
    setActionError("");
    try {
      await cancelDispatch({ id });
    } catch (cause) { setActionError(cliErrorText(cause)); }
  };
  /** What SessionList reads: display title, tree parent and the mutation handles. */
  const listMeta = useMemo(() => {
    const byId = new Map(tree.map((row) => [row.id, row]));
    const map = new Map<CliSessionKey, WorkbenchMeta>();
    for (const row of tree) {
      if (!row.sessionKey) continue;
      const parent = row.parentId ? byId.get(row.parentId) : undefined;
      map.set(row.sessionKey, {
        title: row.title,
        parent: parent?.sessionKey ?? null,
        parentId: row.parentId,
        kind: row.kind === "side" ? "side" : row.kind === "fork" ? "fork" : row.kind === "worker" ? "worker" : undefined,
        archived: row.archived,
        id: row.id,
        version: row.version,
        ...(row.activeAccountId ? { activeAccountId: row.activeAccountId } : {}),
        ...(row.hasPendingHandoff ? { hasPendingHandoff: true } : {}),
      });
    }
    return map;
  }, [tree]);
  /** The session list's names and nesting for the timeline, as one map that stays the same while they do. */
  const timelineNameList = useMemo(() => {
    if (!active || !canViewTimeline) return "[]";
    return JSON.stringify(sessions.map((s): [CliSessionKey, RowName] => {
      const own = listMeta.get(s.key), binding = teams.index.workerBySession.get(s.key);
      return [s.key, { title: listTitle(s, teamSessionTitle(teams.index, s.key, own?.title)), parent: binding?.run.leadKey || own?.parent || forkParentKey(s) || null }];
    }));
  }, [active, canViewTimeline, sessions, listMeta, teams.index]);
  const timelineNames = useMemo(
    () => (timelineNameList === "[]" ? EMPTY_TIMELINE_NAMES : new Map<CliSessionKey, RowName>(JSON.parse(timelineNameList) as [CliSessionKey, RowName][])),
    [timelineNameList],
  );
  const [selection, setSelectedKey] = useState<Selection>(() => {
    const initial = readSelected();
    return initial === "timeline" && !canViewTimeline ? null : initial;
  });
  const runWorkbenchAction = useCallback(async (action: "fork" | "rename" | "archive" | "restore" | "delete", session: CliSessionView, value?: { title?: string; row?: WorkbenchMeta; launch?: CliLaunchOptions; forkAt?: CliForkPoint }): Promise<{ key?: CliSessionKey }> => {
    if (isLaunchKey(session.key)) throw new Error("会话还在启动");
    if (action === "fork") {
      // the branch row exists first; the device session binds to it on start
      const created = await branchSession(session.key, value?.title ?? "", crypto.randomUUID());
      // forkFrom: the child carries the parent's conversation instead of starting blank
      let started: { key: CliSessionKey };
      try {
        started = await startSession(session.deviceId, session.engine, session.cwd, { parentId: created.id, forkFrom: session.key, ...(value?.forkAt ? { forkAt: value.forkAt } : {}), ...value?.launch });
      } catch (cause) {
        // a row that never got its session would sit in Core unseen: settle it,
        // and let the list show why (an old executor or a harness without fork)
        await deleteWorkbenchSession({ id: created.id, expectedVersion: created.version }).catch(() => undefined);
        void reload();
        throw new Error(cliErrorText(cause, "分支会话启动失败"));
      }
      void reload();
      return { key: started.key };
    }
    // a session the workbench never touched has no logical row: its key is
    // enough, Core creates the row with this first change
    const id = value?.row?.id, version = value?.row?.version;
    const ref: WorkbenchRef = id && version !== undefined ? { id, expectedVersion: version } : { key: session.key };
    if (action === "archive" || action === "delete") {
      const completed = await removeFromDirectory(action, session.key, ref, listTitle(session, value?.row?.title));
      if (completed) setSelectedKey(current => current && current !== "tasks" && current !== "timeline" && completed.has(current) ? null : current);
      return {};
    }
    if (action === "rename") await renameWorkbenchSession(ref, value?.title ?? "");
    else await archiveWorkbenchSession(ref, false);
    void reload();
    return {};
  }, [reload, removeFromDirectory]);
  useEffect(() => {
    if (!canViewTimeline && selection === "timeline") setSelectedKey(null);
  }, [canViewTimeline, selection]);
  const selectedKey = selection === "timeline" || selection === "tasks" || (selection && pendingRemoval.has(selection)) ? null : selection;
  useEffect(() => retainIdleGate(), []);
  const mobilePrefetch = !sidebarList || desktop?.platform === "android";
  const prefetchedHot = useRef(new Map<string, number>());
  const activeSessionRunningRef = useRef(false);
  activeSessionRunningRef.current = Boolean(active && selectedKey && sessions.some((session) => session.key === selectedKey && session.state === "running"));
  const isPrefetchBusy = useCallback(() => activeSessionRunningRef.current, []);
  const busySourceId = useId();
  const hotScope = (active || prefetch) && !review && serverLoaded && status === "open" ? localCacheScope() : undefined;
  const hotCandidates = useMemo(() => {
    if (!hotScope) return [] as Array<Pick<CliSessionView, "key" | "lastActivityAt">>;
    const activeKey = active ? selectedKey : null;
    const eligible = sessions.filter((session) => session.key !== activeKey && !isLaunchKey(session.key) && session.state !== "running");
    return selectHotSessions(eligible, mobilePrefetch ? 3 : undefined)
      .map((session) => ({ key: session.key, lastActivityAt: session.lastActivityAt }));
  }, [hotScope, active, selectedKey, sessions, mobilePrefetch]);
  const hotCandidatesRef = useRef(hotCandidates);
  hotCandidatesRef.current = hotCandidates;
  const hotPrefetchKey = hotScope && hotCandidates.length
    ? `${hotScope}\n${mobilePrefetch ? "m" : "d"}\n${hotCandidates.map((session) => `${session.key}\0${session.lastActivityAt}`).join("\n")}`
    : "";
  useEffect(() => {
    if (!hotPrefetchKey || !hotScope) return;
    const scope = hotScope;
    const candidates = hotCandidatesRef.current;
    const intervalMs = mobilePrefetch ? 1500 : 400;
    const idleOptions = { isBusy: isPrefetchBusy };
    const controller = new AbortController();
    const stillPending = (key: CliSessionKey, lastActivityAt: number, stampKey: string) => {
      if (controller.signal.aborted || !stream.isOpen || localCacheScope() !== scope) return false;
      if (!isEnvironmentIdle(idleOptions)) return false;
      const current = hotCandidatesRef.current.find((item) => item.key === key);
      if (!current || current.lastActivityAt !== lastActivityAt) return false;
      return prefetchedHot.current.get(stampKey) !== lastActivityAt;
    };
    void (async () => {
      if (!await sleepWithSignal(3000, controller.signal)) return;
      for (const session of candidates) {
        const stampKey = `${scope}\0${session.key}`;
        if (controller.signal.aborted || !stream.isOpen || localCacheScope() !== scope) return;
        if (prefetchedHot.current.get(stampKey) === session.lastActivityAt) continue;
        const ran = await runInPrefetchSlot(controller.signal, async () => {
          if (!stillPending(session.key, session.lastActivityAt, stampKey)) return false;
          const ok = await prefetchHotSession(
            stream,
            scope,
            session,
            controller.signal,
            () => stillPending(session.key, session.lastActivityAt, stampKey),
          );
          if (ok && stillPending(session.key, session.lastActivityAt, stampKey)) {
            prefetchedHot.current.set(stampKey, session.lastActivityAt);
          }
          return true;
        }, idleOptions);
        if (controller.signal.aborted || !stream.isOpen || localCacheScope() !== scope) return;
        if (ran && !await sleepWithSignal(intervalMs, controller.signal)) return;
      }
    })();
    return () => {
      controller.abort();
    };
  }, [hotPrefetchKey, hotScope, mobilePrefetch, stream, isPrefetchBusy]);
  const requestsRef = useRef(requests);
  requestsRef.current = requests;
  const launcher = useLaunches(
    sessions,
    reload,
    (key) => requestsRef.current.store.get(key)?.some((record) => cardState(record, requestsRef.current.now) === "pending") ?? false,
  );
  const localNavigation = useState<"list" | "pane">("list");
  const [mobileView, commitMobileView] = mobileNavigation ?? localNavigation;
  const [creating, setCreating] = useState<{ id: number; deviceId?: string; cwd?: string; resume?: NewSessionForm } | null>(null);
  // An unsent new-session form survives looking at another session, so its folder and options stay as chosen.
  const newSessionForm = useRef<NewSessionForm | null>(null);
  const [autoFocusKey, setAutoFocusKey] = useState<CliSessionKey | null>(null);
  const [peek, setPeek] = useState<{ key: CliSessionKey; anchor: HTMLElement | null } | null>(null);
  const openPeek = useCallback((key: CliSessionKey, anchor: HTMLElement | null = null) => {
    setPeek(current => current?.key === key ? null : { key, anchor });
  }, []);
  const closePeek = useCallback(() => setPeek(null), []);
  const canPin = useMinWidth(PIN_MIN_WIDTH);
  const canSpacePeek = useMinWidth(SPACE_PEEK_MIN_WIDTH);
  const [managingAccounts, setManagingAccounts] = useState<{ deviceId: string; authAccountId?: string } | null>(null);
  const [confirmSwitch, setConfirmSwitch] = useState<{ key: CliSessionKey; accountId: string; accountName: string; reason: "session_busy" | "handoff_start_unknown"; expectedStartOpId?: string } | null>(null);
  const [switchingAccount, setSwitchingAccount] = useState(false);

  // Remember only a jump from the current lead to its own worker. A worker
  // opened directly from the board or directory goes straight back there.
  const [origin, setOrigin] = useState<{ key: CliSessionKey; board: boolean; lead?: CliSessionKey } | null>(null);
  // Rotation can temporarily show the desktop sidebar. Keep the originating
  // board mounted until navigation actually changes the selection.
  const paneOrigin = mobileView === "pane" && !creating && origin?.key === selectedKey ? origin : null;
  const fromBoard = !!paneOrigin?.board;
  const leadKey = !sidebarList ? paneOrigin?.lead : undefined;
  const returnLead = leadKey && !pendingRemoval.has(leadKey) && sessions.some(s => s.key === leadKey) ? leadKey : null;
  const navGenRef = useRef(0);
  const activeRef = useRef(active);
  activeRef.current = active;
  const selectedKeyRef = useRef(selectedKey);
  selectedKeyRef.current = selectedKey;
  // On phones the directory and the open session are two pages.
  const setMobileView = useCallback((next: "list" | "pane") => {
    if (sidebarList || next === mobileViewRef.current) commitMobileView(next);
    else pageMove(next === "pane" ? "push" : "pop", () => commitMobileView(next),
      next === "list" ? () => releaseRow(`.cli-list [data-session-key="${CSS.escape(selectedKeyRef.current ?? "")}"]`) : undefined);
  }, [commitMobileView, sidebarList]);
  const mobileViewRef = useRef(mobileView);
  mobileViewRef.current = mobileView;
  const sideTabIdRef = useRef<string | undefined>(undefined);
  const teamsIndexRef = useRef(teams.index);
  teamsIndexRef.current = teams.index;

  const [notificationOpen, setNotificationOpen] = useState<{ key: CliSessionKey; nonce: number }>();
  const select = useCallback((key: CliSessionKey | null, keepComposerFocus = false, notificationNonce?: number) => {
    navGenRef.current += 1;
    setNotificationOpen(key && notificationNonce ? { key, nonce: notificationNonce } : undefined);
    didSelect.current=true;
    setOrigin(null);
    setCreating(null);
    setPeek(null);
    setAutoFocusKey(keepComposerFocus ? key : null);
    setSelectedKey(key);
    if (key) setMobileView("pane");
    onExitSettings?.();
  }, [onExitSettings, setMobileView]);
  const handledOpenNonce = useRef<number | null>(null);
  useEffect(() => {
    if (!active || !openSession?.key || handledOpenNonce.current === openSession.nonce) return;
    handledOpenNonce.current = openSession.nonce;
    select(openSession.key, false, openSession.fromNotification ? openSession.nonce : undefined);
  }, [active, openSession, select]);
  const openBoardSession = (key: CliSessionKey) => {
    select(key);
    if (!sidebarList) setOrigin({ key, board: true });
  };
  const openRelatedSession = useCallback((key: CliSessionKey) => {
    const currentSelected = selectedKeyRef.current;
    if (key === currentSelected) return;
    select(key);
    if (sidebarList || !currentSelected) return;
    const workerMap = teamsIndexRef.current.workerBySession;
    if (workerMap.get(key)?.run.leadKey === currentSelected) {
      setOrigin({ key, board: fromBoard, lead: currentSelected });
    } else if (fromBoard && workerMap.get(currentSelected)?.run.leadKey === key) {
      setOrigin({ key, board: true });
    }
  }, [select, sidebarList, fromBoard]);
  const leavePane = useCallback(() => {
    navGenRef.current += 1;
    if (returnLead) {
      select(returnLead);
      if (fromBoard) setOrigin({ key: returnLead, board: true });
      return;
    }
    setOrigin(null);
    if (fromBoard) setSelectedKey("tasks");
    else setMobileView("list");
  }, [returnLead, select, fromBoard, setMobileView]);
  const visibleOrder = useRef<CliSessionKey[]>([]);
  const slotted = typeof sidebar === "function" && sidebarList;
  const listMounted = slotted ? true : !settingsView;
  const listVisible = active && listMounted && (sidebarList || mobileView === "list");
  const [listForkPending, setListForkPending] = useState(false);
  const listNeedsSync = listVisible || listForkPending;
  const sideRef = useRef<HTMLElement>(null);
  const sideScrollTopRef = useRef(0);
  const listVisibleRef = useRef(listVisible);
  listVisibleRef.current = listVisible;
  useLayoutEffect(() => {
    if (!listVisible) {
      if (!sidebarList) syncPhoneChrome(true);
      return;
    }
    const side = sideRef.current;
    if (!side) return;
    const saved = sideScrollTopRef.current;
    if (saved > 0 && side.scrollTop !== saved) {
      side.scrollTop = saved;
    }
    sideScrollTopRef.current = side.scrollTop;
    if (!sidebarList) syncPhoneChrome(true);
  }, [listVisible, sidebarList]);
  useEffect(() => {
    if (!active || !listMounted) return;
    const mac = /Mac/i.test(navigator.platform || navigator.userAgent);
    const switchSession = (event: KeyboardEvent) => {
      const modifier = mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
      if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || !modifier || !event.altKey ||
        event.shiftKey || (event.key !== "ArrowDown" && event.key !== "ArrowUp")) return;
      const keys = visibleOrder.current;
      if (!keys.length || document.querySelector('dialog[open], [aria-modal="true"]')) return;
      const index = selectedKey ? keys.indexOf(selectedKey) : -1;
      const step = event.key === "ArrowDown" ? 1 : -1;
      const next = index < 0 ? (step === 1 ? 0 : keys.length - 1) : (index + step + keys.length) % keys.length;
      event.preventDefault();
      select(keys[next]);
    };
    window.addEventListener("keydown", switchSession);
    return () => window.removeEventListener("keydown", switchSession);
  }, [active, listMounted, select, selectedKey]);

  const canForkCliSession = useCallback((target: CliSessionView, dev: CliDeviceView | undefined) => {
    if (isLaunchKey(target.key)) return false;
    if (teams.index.workerBySession.has(target.key)) return false;
    const parent = listMeta.get(target.key)?.parent;
    if (parent && listMeta.get(parent)?.parent) return false;
    return !!dev?.online && (target.engine === "pi" || dev.cliAgents?.terminal?.ready !== false) && !!dev.cliAgents?.forkEngines?.includes(target.engine);
  }, [teams.index.workerBySession, listMeta]);

  /** From a reply (`at`): the branch ends there on executors that can cut a session; older ones carry it whole. */
  const forkCliSession = useCallback(async (target: CliSessionView, at?: CliForkPoint) => {
    const originMainKey = selectedKeyRef.current;
    const originSideTabId = sideTabIdRef.current;
    const originMobileView = mobileViewRef.current;
    const capturedNavGen = navGenRef.current;
    const dev = devices.find((d) => d.id === target.deviceId);
    const forkAt = at && dev?.cliAgents?.features?.includes("forkAt") ? at : undefined;
    const res = await runWorkbenchAction("fork", target, forkAt ? { forkAt } : undefined);
    if (!res.key) throw new Error("分支会话启动失败");
    // Only navigate to the new branch if the user did not navigate away (list/tasks/timeline/settings/tabs/workspace) while awaiting fork.
    if (
      activeRef.current
      && navGenRef.current === capturedNavGen
      && selectedKeyRef.current === originMainKey
      && sideTabIdRef.current === originSideTabId
      && mobileViewRef.current === originMobileView
    ) {
      select(res.key);
    }
  }, [runWorkbenchAction, select, devices]);

  useEffect(() => {
    if (!isLaunchKey(selection)) writeSelected(selection);
  }, [selection]);

  // Stable React pane key across `launch:... -> target` and `continueSession` key promotions
  // so neither SessionPane, TranscriptView, nor Composer unmounts mid-flight.
  const paneKeyAliases = useRef(new Map<CliSessionKey, string>());
  const logicalPaneKey = (key: CliSessionKey) => paneKeyAliases.current.get(key) ?? key;

  const rekeyPinnedRef = useRef<(previous: CliSessionKey, next: CliSessionKey) => void>(() => {});
  const replaceSelection = useCallback((previous: CliSessionKey, next: CliSessionKey) => {
    if (previous !== next) {
      paneKeyAliases.current.set(next, paneKeyAliases.current.get(previous) ?? previous);
      rekeyPinnedRef.current(previous, next);
    }
    setOrigin(current => {
      if (current?.key === previous) return { ...current, key: next };
      if (current?.lead === previous) return { ...current, lead: next };
      return current;
    });
    setSelectedKey((current) => current === previous ? next : current);
  }, []);

  // Follow logical workbench sessionKey changes (e.g. Scheme C cross-account handoff) without unmounting SessionPane.
  const selectedWorkbenchRef = useRef<{ key: CliSessionKey; id: string } | null>(null);
  useEffect(() => {
    if (!selectedKey || isLaunchKey(selectedKey)) { selectedWorkbenchRef.current = null; return; }
    const direct = tree.find((row) => row.sessionKey === selectedKey);
    if (direct) {
      selectedWorkbenchRef.current = { key: selectedKey, id: direct.id };
      return;
    }
    const prev = selectedWorkbenchRef.current;
    if (prev && prev.key === selectedKey) {
      const moved = tree.find((row) => row.id === prev.id);
      if (moved?.sessionKey && moved.sessionKey !== selectedKey) {
        selectedWorkbenchRef.current = { key: moved.sessionKey, id: moved.id };
        transferComposerDraft(selectedKey, moved.sessionKey);
        replaceSelection(selectedKey, moved.sessionKey);
      }
    }
  }, [selectedKey, tree, replaceSelection]);

  useEffect(() => {
    if (confirmSwitch && !sessions.some((s) => s.key === confirmSwitch.key)) {
      setConfirmSwitch(null);
      setActionError("会话状态已变化，已刷新列表");
    }
  }, [confirmSwitch, sessions, setActionError]);

  const handleSwitchAccount = useCallback(async (session: CliSessionView, accountId: string, forceStop = false, expectedStartOpId?: string) => {
    setSwitchingAccount(true);
    setActionError("");
    try {
      await switchSessionAccount(session.key, accountId, forceStop, expectedStartOpId);
      setConfirmSwitch(null);
      void reload();
    } catch (cause) {
      const rawMsg = cause instanceof CliApiError && cause.code === "busy" ? (cause.detail || cause.message || "") : "";
      const isUnknownStart = rawMsg === "handoff_start_unknown" || rawMsg.startsWith("handoff_start_unknown:");
      const nextStartOpId = rawMsg.startsWith("handoff_start_unknown:") ? rawMsg.slice("handoff_start_unknown:".length) || undefined : undefined;
      const busyReason = isUnknownStart
        ? "handoff_start_unknown" as const
        : (rawMsg === "session_busy" ? "session_busy" as const : null);
      if (busyReason && (!forceStop || (busyReason === "handoff_start_unknown" && nextStartOpId !== expectedStartOpId))) {
        const acc = devicesRef.current.find((d) => d.id === session.deviceId)?.accounts?.find((a) => a.id === accountId);
        setConfirmSwitch({ key: session.key, accountId, accountName: acc?.name ?? "目标账号", reason: busyReason, expectedStartOpId: nextStartOpId });
      } else {
        if (expectedStartOpId) {
          setConfirmSwitch(null);
          void reload();
        }
        setActionError(cliErrorText(cause, "切换账号失败"));
      }
    } finally {
      setSwitchingAccount(false);
    }
  }, [reload, setActionError]);

  // archived (and the older "hidden") sessions stay in the groups: the list shows them in its archive view
  // sessions still starting show first; a started one keeps its placeholder until its first message is out
  // Keep the last list snapshot while the mobile directory is hidden so entering/chatting skips regrouping/sorting.
  const listedCacheRef = useRef<{
    launches: typeof launcher.launches;
    sessions: typeof sessions;
    pendingRemoval: typeof pendingRemoval;
    value: CliSessionView[];
  } | null>(null);
  const listed = useMemo(() => {
    if (!active) {
      listedCacheRef.current = null;
      return EMPTY_LISTED;
    }
    const cached = listedCacheRef.current;
    if (!listNeedsSync) return cached?.value ?? EMPTY_LISTED;
    if (cached && cached.launches === launcher.launches && cached.sessions === sessions && cached.pendingRemoval === pendingRemoval) {
      return cached.value;
    }
    const starting = new Set(launcher.launches.map((launch) => launch.target).filter(Boolean));
    const value = [...launcher.launches.map(launchRow), ...sessions.filter(session => !starting.has(session.key) && !pendingRemoval.has(session.key))];
    listedCacheRef.current = { launches: launcher.launches, sessions, pendingRemoval, value };
    return value;
  }, [active, listNeedsSync, launcher.launches, sessions, pendingRemoval]);
  const groupsCacheRef = useRef<{
    devices: typeof devices;
    deviceNames: typeof deviceNames;
    listed: typeof listed;
    value: ReturnType<typeof groupSessions>;
  } | null>(null);
  const groups = useMemo(() => {
    if (!active) {
      groupsCacheRef.current = null;
      return EMPTY_GROUPS;
    }
    const cached = groupsCacheRef.current;
    if (!listNeedsSync) return cached?.value ?? EMPTY_GROUPS;
    if (cached && cached.devices === devices && cached.deviceNames === deviceNames && cached.listed === listed) {
      return cached.value;
    }
    const value = groupSessions(devices, listed, true, deviceNames);
    groupsCacheRef.current = { devices, deviceNames, listed, value };
    return value;
  }, [active, listNeedsSync, devices, deviceNames, listed]);
  const launching = launcher.launches.find((launch) => launch.key === selectedKey) ?? null;
  const devicesRef = useRef(devices);
  devicesRef.current = devices;
  const dirSource = useCallback((deviceId: string) => apiDirectorySource(deviceId, () => {
    const device = devicesRef.current.find((entry) => entry.id === deviceId);
    return device?.wakeable ? ["dirs"] : device?.cliAgents?.features;
  }), []);
  const recentFor = useCallback((deviceId: string) => recentCwds(sessions, deviceId), [sessions]);
  const [pastePreview, setPastePreview] = useState<{ card: PastedTextCard; onExpand: () => void; onRemove: () => void } | null>(null);
  const inspectPaste = useCallback((card: PastedTextCard, onExpand: () => void, onRemove: () => void) => {
    setPastePreview({ card, onExpand, onRemove });
  }, []);
  // The preview owns callbacks into one composer. Drop them before a different pane paints.
  useLayoutEffect(() => { setPastePreview(null); }, [active, selectedKey, creating, mobileView]);
  const create = useCallback((next: { deviceId?: string; cwd?: string }, project = false) => {
    const kept = newSessionForm.current;
    let resume = kept && (kept.touched || hasComposerDraft(kept.draftKey)) ? kept : undefined;
    // 「+」 on a project row names its folder. The message and the other options still carry over.
    if (resume && project) {
      const deviceId = next.deviceId ?? resume.deviceId;
      resume = { ...resume, deviceId, dir: next.cwd ? { path: next.cwd, create: false } : null, git: undefined,
        ...(deviceId === resume.deviceId ? {} : { choice: { model: "", effort: "" } }) };
    }
    navGenRef.current += 1;
    setPastePreview(null);
    setOrigin(null);
    setCreating({ ...next, id: navGenRef.current, resume });
    setPeek(null);
    setMobileView("pane");
    onExitSettings?.();
  }, [onExitSettings, setMobileView]);
  const keepNewSessionForm = useCallback((form: NewSessionForm) => { newSessionForm.current = form; }, []);
  // A background launch can replace the placeholder without taking the user out of the directory.
  useEffect(() => {
    const moved = launcher.done.find((launch) => launch.key === selectedKey);
    if (!moved?.target) return;
    if (document.activeElement?.matches("textarea") || autoFocusKey === moved.key) {
      setAutoFocusKey(moved.target);
    }
    transferComposerDraft(moved.key, moved.target);
    replaceSelection(moved.key, moved.target);
  }, [launcher.done, selectedKey, autoFocusKey, replaceSelection]);
  const selected = sessions.find(s => s.key===selectedKey && !review?.records[s.key]?.deleted && !review?.records[s.key]?.archived && review?.records[s.key]?.kind!=="side" && (review || (listMeta.get(s.key)?.kind!=="side" && !s.sideOf))) ?? null;
  // a session being started opens as itself; the computer starts it in the background
  const paneSession = useMemo(() => (launching ? launchRow(launching) : selected), [launching, selected]);
  const emptyPane = !paneSession && !creating && selection !== "timeline" && selection !== "tasks";
  useEffect(() => {
    if (!sidebarList && mobileView === "pane" && loaded && emptyPane) leavePane();
  }, [sidebarList, mobileView, loaded, emptyPane, leavePane]);
  const openComposer = useEventCallback(() => {
    if (creating) { setMobileView("pane"); onExitSettings?.(); }
    else create({ deviceId: selected?.deviceId, cwd: selected ? projectOf(selected, review?.checkouts?.[selected.cwd]?.project).root || undefined : undefined });
  });
  useEffect(() => {
    if (!createRef) return;
    createRef.current = active ? openComposer : null;
    return () => { if (createRef.current === openComposer) createRef.current = null; };
  });
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const sessionsByKeyRef = useRef<Map<CliSessionKey, CliSessionView>>(new Map());
  sessionsByKeyRef.current = useMemo(() => new Map(sessions.map((s) => [s.key, s] as const)), [sessions]);
  const sessionDisplayTitle = useCallback((key: CliSessionKey) => {
    const entry = sessionsRef.current.find(s => s.key === key);
    if (!entry) return listMeta.get(key)?.title || "会话";
    return listTitle(entry, teamSessionTitle(teams.index, key, listMeta.get(key)?.title));
  }, [listMeta, teams.index]);
  const sideHost = useMemo(() => review ? undefined : { meta: listMeta, title: sessionDisplayTitle, refresh: reload }, [review, listMeta, sessionDisplayTitle, reload]);
  const sideChats = useSideChats(selectedKey, sessions, sideHost, {
    pinnedEnabled: canPin,
    sessionsLoaded: loaded && !error,
    storageScope: accountScope,
  });
  rekeyPinnedRef.current = sideChats.rekeyPinned;
  const pinSession = useCallback((key: CliSessionKey) => {
    if (!canPin) return;
    navGenRef.current += 1;
    setCreating(null);
    setPeek(null);
    onExitSettings?.();
    sideChats.pin(key);
  }, [canPin, onExitSettings, sideChats.pin]);
  const pin = canPin ? pinSession : undefined;
  const sessionActions = useMemo<CliSessionActions>(() => ({ pin, openPeek, closePeek }), [pin, openPeek, closePeek]);
  // the 「任务」 entry counts open dispatches and live collaborations from data already on hand, without reading the board
  const openTaskCountCacheRef = useRef<{
    attention: typeof attention;
    activeRuns: typeof teams.index.activeRunByLead;
    value: number;
  } | null>(null);
  const openTaskCount = useMemo(() => {
    if (!active) {
      openTaskCountCacheRef.current = null;
      return 0;
    }
    const cached = openTaskCountCacheRef.current;
    if (!listNeedsSync) return cached?.value ?? 0;
    if (cached && cached.attention === attention && cached.activeRuns === teams.index.activeRunByLead) {
      return cached.value;
    }
    let count = 0;
    for (const view of attention?.byKey.values() ?? []) if (view.dispatch) count += 1;
    for (const run of teams.index.activeRunByLead.values()) if (isRunLive(run.status)) count += 1;
    openTaskCountCacheRef.current = { attention, activeRuns: teams.index.activeRunByLead, value: count };
    return count;
  }, [active, listNeedsSync, attention, teams.index.activeRunByLead]);
  const windowsChrome = desktop?.platform === "win32";
  const openFloat = windowsChrome && !review ? desktop?.openFloat : undefined;
  const [collapsedTabId, setCollapsedTabId] = useState<string>();
  const collapsedTab = !sideChats.selected && collapsedTabId
    ? sideChats.tabs.find(tab => tab.id === collapsedTabId) : undefined;
  const [executionHost, setExecutionHost] = useState<HTMLDivElement | null>(null);
  const mobileExecution = !!sideChats.execution && !sidebarList;
  const committedSideTabId = sideChats.selected?.id;
  sideTabIdRef.current = committedSideTabId;
  const navRouteSig = `${active ? "1" : "0"}\0${selection ?? ""}\0${mobileView}\0${creating ? "1" : "0"}\0${settingsView ? "1" : "0"}\0${committedSideTabId ?? ""}`;
  const prevNavRouteSigRef = useRef(navRouteSig);
  useLayoutEffect(() => {
    if (prevNavRouteSigRef.current !== navRouteSig) {
      prevNavRouteSigRef.current = navRouteSig;
      navGenRef.current += 1;
    }
  }, [navRouteSig]);
  const sideChatsRef = useRef(sideChats);
  sideChatsRef.current = sideChats;
  const mobileExecutionRef = useRef(mobileExecution);
  mobileExecutionRef.current = mobileExecution;
  const collapseSide = useCallback(() => {
    navGenRef.current += 1;
    const sc = sideChatsRef.current;
    const isMobExec = mobileExecutionRef.current;
    if (windowsChrome || sc.selected?.pinned || (sc.execution && !isMobExec)) setCollapsedTabId(sc.selected?.id);
    sc.select(isMobExec ? sc.execution?.source ?? null : null);
  }, [windowsChrome]);
  const executionDockValue = useMemo(
    () => ({ host: executionHost, target: sideChats.execution, open: sideChats.openExecution, back: collapseSide }),
    [executionHost, sideChats.execution, sideChats.openExecution, collapseSide],
  );
  const activeTab = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (windowsChrome || sideChats.execution) activeTab.current?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [windowsChrome, sideChats.selected?.id, sideChats.execution]);
  /** Side chats start a new session on the session's computer, so it must run there (the preview fixture only has Claude). */
  const canSide = (entry: CliSessionView) => review ? entry.engine==="claude"
    : (entry.engine==="claude" || entry.engine==="codex" || entry.engine==="zcode" || entry.engine==="pi" || entry.engine==="agy") && entry.online && !!devices.find(d => d.id===entry.deviceId)?.cliAgents?.engines.includes(entry.engine);
  const {draft:sideDraft,session:side,file:sideFile}=sideChats;
  const localDeviceId=useLocalDeviceId();
  const localDeviceIdRef = useRef(localDeviceId);
  localDeviceIdRef.current = localDeviceId;
  const openFileTab=sideChats.openFile;
  const openFile=useCallback<CliOpenFile>((key,ref,external)=>{
    const owner=sessionsRef.current.find(s=>s.key===key);
    // Ctrl/⌘ on the session's own computer: straight to the file's default app
    if(external && owner && owner.deviceId===localDeviceIdRef.current && desktop?.openPath){
      void desktop.openPath(resolveFileRef(owner.cwd,ref.path)).then(result=>{if(!result.ok)openFileTab(key,ref)},()=>openFileTab(key,ref));
      return;
    }
    openFileTab(key,ref);
  },[openFileTab]);
  // the right panel's width, dragged on its left edge; remembered, double-click restores the default
  const bodyRef=useRef<HTMLDivElement>(null);
  const [sideWidth,setSideWidth]=useState<number|null>(()=>{try{const value=Number(localStorage.getItem(SIDE_WIDTH_KEY));return value>=SIDE_MIN?value:null}catch{return null}});
  const [resizing,setResizing]=useState(false);
  const resizeSide=useCallback((clientX:number)=>{
    const box=bodyRef.current?.getBoundingClientRect();
    if(!box)return;
    setSideWidth(Math.round(Math.max(SIDE_MIN,Math.min(box.right-clientX,box.width-CONVERSATION_MIN))));
  },[]);
  const saveSideWidth=useCallback(()=>{setSideWidth(width=>{try{if(width)localStorage.setItem(SIDE_WIDTH_KEY,String(width))}catch{}return width})},[]);
  useEffect(()=>{
    if (!review||!loaded||didSelect.current)return;
    const target=selected || sessions.find(s=>s.key===review.initial);
    if(target){didSelect.current=true;select(target.key)}
  },[review,loaded,selected,sessions,select]);

  const prevPendingRef = useRef<Map<CliSessionKey, number>>(EMPTY_PENDING);
  const pending = useMemo(() => {
    if (!active) {
      prevPendingRef.current = EMPTY_PENDING;
      return EMPTY_PENDING;
    }
    const counts = pendingCounts(requests.store, requests.now);
    for (const launch of launcher.launches) {
      const count = launch.target ? counts.get(launch.target) : undefined;
      if (count) counts.set(launch.key, count);
    }
    const prev = prevPendingRef.current;
    if (prev.size === counts.size) {
      let same = true;
      for (const [key, count] of counts) {
        if (prev.get(key) !== count) {
          same = false;
          break;
        }
      }
      if (same) return prev;
    }
    prevPendingRef.current = counts;
    return counts;
  }, [active, requests.store, requests.now, launcher.launches]);

  // one notification per new request, and per session that starts waiting, while the page is hidden (web/desktop)
  const previous = useRef<Map<string, CliSessionView["state"]> | null>(null);
  const previousRequests = useRef<Set<string> | null>(null);
  useEffect(() => {
    if (desktop?.platform === "android") return;
    if (!active || !loaded) {
      previous.current = null;
      previousRequests.current = null;
      return;
    }
    const open = pendingViews(requests.store, requests.now);
    const told = new Set<string>();
    for (const request of newRequests(previousRequests.current, open)) {
      if (notifyRequest(request, sessions.find((session) => session.key === request.key), select)) told.add(request.key);
    }
    for (const session of newlyWaiting(previous.current, sessions)) if (!told.has(session.key)) notifyWaiting(session, select);
    previous.current = sessionStates(sessions);
    previousRequests.current = new Set(open.map((request) => request.id));
  }, [active, loaded, sessions, requests.store, requests.now, select]);

  const paneVisibleForNotify = active && !settingsView && !creating && (sidebarList || (mobileView === "pane" && !sideChats.selected && !pastePreview));
  const activeAndroidCliKey = paneVisibleForNotify && paneSession && !isLaunchKey(paneSession.key) ? paneSession.key : null;

  useEffect(() => {
    if (desktop?.platform !== "android" || !active) return;
    const report = () => {
      if (document.visibilityState === "hidden") return;
      void desktop?.setActiveView?.(activeAndroidCliKey ? { kind: "cli", key: activeAndroidCliKey } : { kind: "none" }).catch(() => undefined);
    };
    report();
    window.addEventListener("focus", report);
    document.addEventListener("visibilitychange", report);
    return () => {
      window.removeEventListener("focus", report);
      document.removeEventListener("visibilitychange", report);
    };
  }, [active, activeAndroidCliKey]);

  // Use the live card, never copy potentially sensitive arguments into team history.
  const permissionDetail = useCallback((key: CliSessionKey, id: string) => requests.store.get(key)
    ?.find(record => record.view.id === id && record.view.kind === "permission" && cardState(record, requests.now) === "pending")
    ?.view.detail?.trim(), [requests.store, requests.now]);
  const requestFor = useCallback((key: CliSessionKey, id: string) => requests.store.get(key)
    ?.find(record => record.view.id === id && cardState(record, requests.now) === "pending")
    ?.view, [requests.store, requests.now]);
  const waitingLines = useMemo(() => {
    const map = new Map<CliSessionKey, string>(fallbackWaitingLines ?? []);
    if (!active) return map;
    for (const [key, records] of requests.store) {
      let oldest: CliRequestView | undefined;
      for (const record of records) {
        if (cardState(record, requests.now) !== "pending") continue;
        if (!oldest || record.view.createdAt < oldest.createdAt) oldest = record.view;
      }
      if (oldest) map.set(key, formatRequestWaitingLine(oldest));
    }
    return map;
  }, [active, requests.store, requests.now, fallbackWaitingLines]);
  // Compute live WebSocket waiting items inside CliAgentsWorkspace and only notify AgentDesktop when their content actually changes.
  // When there are 0 waiting items, do not push outer state updates at all so running sessions never re-render AgentDesktop.
  const livePendingRequests = useMemo(
    () => (!active || sidebarList ? [] : pendingViews(requests.store, requests.now)),
    [active, sidebarList, requests.store, requests.now],
  );
  const liveWorkbench = useMemo(() => {
    if (!active || sidebarList) return undefined;
    const map = new Map<CliSessionKey, LiveWorkbenchEntry>();
    for (const row of tree) {
      if (!row.sessionKey) continue;
      map.set(row.sessionKey, {
        title: row.title,
        archived: row.archived,
        deleted: row.deleted || pendingRemoval.has(row.sessionKey),
      });
    }
    for (const key of pendingRemoval) {
      if (!map.has(key)) map.set(key, { title: "", deleted: true });
    }
    return map;
  }, [active, sidebarList, tree, pendingRemoval]);
  // A fresh list clears open cards before its per-session request frames.
  // Until this connection's attention and corresponding frames arrive, an
  // empty store cannot establish that another device answered.
  const {pendingKeys, retry: retryWaiting} = usePendingRequestKeys(stream, requests.replacePending);
  const waitingSynced = status === "open" && serverLoaded && pendingKeys !== null;
  const lastSentLiveFeedSigRef = useRef("");
  useAgentActivity({
    enabled: active && !sidebarList && loaded, sessions, runByLead: teams.index.activeRunByLead,
    isWorker: (key) => teams.index.workerBySession.has(key), viewing: mobileView === "pane" ? selectedKey as CliSessionKey | null : null,
    titleOf: sessionDisplayTitle, failed: (key) => attention?.byKey.get(key)?.phase === "error", publish: onActivity,
  });
  const onLiveWaitingChangeRef = useRef(onLiveWaitingChange);
  onLiveWaitingChangeRef.current = onLiveWaitingChange;
  useEffect(() => {
    const publish = onLiveWaitingChangeRef.current;
    if (!publish) return;
    if (!active || sidebarList || !loaded) {
      if (lastSentLiveFeedSigRef.current !== "") {
        lastSentLiveFeedSigRef.current = "";
        publish(null);
      }
      return;
    }
    const scope = accountScope ?? "";
    const boardWaiting = buildLiveBoardWaiting({
      requests: livePendingRequests,
      sessions,
      attention: attention?.byKey,
      workbench: liveWorkbench,
      now: requests.now,
    });
    const closed: string[] = [];
    for (const records of requests.store.values()) {
      for (const record of records) if (record.closed && !record.inferredGone) closed.push("request:" + record.view.id);
    }
    const waitingKeys = new Set<CliSessionKey>(boardWaiting.map((item) => item.sessionKey));
    const waitingRequests = livePendingRequests
      .filter((req) => waitingKeys.has(req.key))
      .sort((a, b) => a.id.localeCompare(b.id));
    const waitingSessions = sessions
      .filter((session) => waitingKeys.has(session.key))
      .sort((a, b) => a.key.localeCompare(b.key));
    const waitingDeviceIds = new Set(waitingSessions.map((session) => session.deviceId));
    const waitingDevices = devices
      .filter((device) => waitingDeviceIds.has(device.id))
      .sort((a, b) => a.id.localeCompare(b.id));
    const waitingTitles = new Map<CliSessionKey, string>();
    if (liveWorkbench) {
      for (const key of waitingKeys) {
        const title = liveWorkbench.get(key)?.title.trim();
        if (title) waitingTitles.set(key, title);
      }
    }
    const signature = liveWaitingFeedSignature({
      scope,
      boardWaiting,
      requests: waitingRequests,
      sessions: waitingSessions,
      devices: waitingDevices,
      workbenchTitles: waitingTitles,
    });
    const sig = JSON.stringify([scope, signature, waitingSynced, pendingKeys, !!retryWaiting, closed, waitingRequests.map(row => row.createdAt)]);
    if (sig === lastSentLiveFeedSigRef.current) return;
    lastSentLiveFeedSigRef.current = sig;
    publish({
      synced: waitingSynced, pendingKeys: pendingKeys ?? [], retryWaiting, closed,
      scope,
      boardWaiting,
      requests: waitingRequests,
      sessions: waitingSessions,
      devices: waitingDevices,
      workbenchTitles: waitingTitles,
    });
  }, [active, sidebarList, loaded, accountScope, livePendingRequests, sessions, devices, attention, liveWorkbench, requests.now, requests.store, waitingSynced, pendingKeys, retryWaiting]);
  useEffect(() => () => {
    if (lastSentLiveFeedSigRef.current !== "") {
      lastSentLiveFeedSigRef.current = "";
      onLiveWaitingChangeRef.current?.(null);
    }
  }, []);
  const answer = requests.answer;

  const hide = useCallback(async (session: CliSessionView, hidden: boolean) => {
    setSessions((current) => current.map((entry) => (entry.key === session.key ? { ...entry, hidden } : entry)));
    try {
      await hideSession(session.key, hidden);
    } catch (cause) {
      setSessions((current) => current.map((entry) => (entry.key === session.key ? { ...entry, hidden: session.hidden } : entry)));
      setError(cliErrorText(cause));
    }
  }, [setSessions, setError]);

  const hideMany = async (projectSessions: readonly CliSessionView[], hidden: boolean) => {
    if (!projectSessions.length) return;
    const before = new Map(projectSessions.map((session) => [session.key, session.hidden]));
    const keys = [...before.keys()];
    // Flip every session in one state update so selected projects disappear or appear together.
    setSessions((current) => current.map((entry) => (before.has(entry.key) ? { ...entry, hidden } : entry)));
    try {
      await hideSessions(keys, hidden);
    } catch (cause) {
      // Older Core only accepts a single `key`: keep the single optimistic flip and send in parallel.
      if (keys.length > 1 && cause instanceof CliApiError && (cause.code === "invalid" || cause.status === 400)) {
        const results = await Promise.allSettled(keys.map((key) => hideSession(key, hidden)));
        const failed = new Set<CliSessionKey>();
        let firstError: unknown;
        results.forEach((result, index) => {
          if (result.status === "rejected") {
            failed.add(keys[index]);
            firstError ??= result.reason;
          }
        });
        if (failed.size) {
          setSessions((current) => current.map((entry) => (failed.has(entry.key) ? { ...entry, hidden: before.get(entry.key)! } : entry)));
          setError(cliErrorText(firstError));
          throw firstError;
        }
        return;
      }
      setSessions((current) => current.map((entry) => (before.has(entry.key) ? { ...entry, hidden: before.get(entry.key)! } : entry)));
      setError(cliErrorText(cause));
      throw cause;
    }
  };

  // Android's back gesture goes up one level inside NexAgent and never switches to NexBot: what sits on top closes
  // first (the app-wide handler does that), then the side panel, the page's own panel, the open page back to the
  // list, the list's search or archive, and last the app goes to the background.
  const listBack = useRef<(() => boolean) | null>(null) as BackStep, paneBack = useRef<(() => boolean) | null>(null) as BackStep;
  const showingSettings = Boolean(settingsView);
  const peekSession = peek ? sessions.find(s => s.key === peek.key) ?? null : null;
  useEffect(() => {
    if (peek && (!active || showingSettings || !peekSession)) setPeek(null);
  }, [peek, active, showingSettings, peekSession]);
  const paneAttention = paneSession ? attention?.byKey.get(paneSession.key) : undefined;
  const paneVisible = active && !showingSettings && !creating && (sidebarList || (mobileView === "pane" && !sideChats.selected && !pastePreview));
  const transcriptPaneVisible = active && (sidebarList || mobileView === "pane");
  const agentForegroundVisible = active && !review && !showingSettings && !creating && (sidebarList || mobileView === "pane");
  useEffect(() => {
    if (!agentForegroundVisible) return;
    return registerBusySource(`agent:${busySourceId}`, isPrefetchBusy);
  }, [agentForegroundVisible, busySourceId, isPrefetchBusy]);
  useSeen(paneVisible ? paneAttention : undefined);
  useSeen(active && !showingSettings && !creating && !pastePreview && sideChats.selected?.pinned && side && (sidebarList || mobileView === "pane")
    ? attention?.byKey.get(side.key) : undefined);
  useEffect(() => {
    if (!active || desktop?.platform !== "android") return;
    // the app-wide handler stands aside while NexAgent is shown, so this one alone answers the gesture;
    // while Settings is open on top of NexAgent, AgentDesktop owns back navigation through Settings.
    const back = () => {
      if (showingSettings) return;
      if (peek) {
        if (!closeAbovePeek()) setPeek(null);
        return;
      }
      if (closeTopLayer()) return;
      if (pastePreview) { setPastePreview(null); return; }
      if (sideChats.selected) { collapseSide(); return; }
      if (paneBack.current?.()) return;
      if (!sidebarList && mobileView === "pane") { leavePane(); return; }
      if (listBack.current?.()) return;
      void desktop?.minimize?.();
    };
    window.addEventListener("nex-android-back", back);
    return () => window.removeEventListener("nex-android-back", back);
  }, [active, showingSettings, peek, pastePreview, sideChats, sidebarList, mobileView, leavePane]);

  const compactRailSessions = useMemo(() => {
    if (!active || !slotted) return EMPTY_LISTED;
    const rows = listed.filter((session) => {
      const meta = listMeta.get(session.key);
      if (review?.records[session.key]?.deleted || review?.records[session.key]?.archived) return false;
      if (meta?.archived || session.archived || session.hidden) return false;
      return !isChildSession(session, review?.records[session.key] ?? meta)
        && !teams.index.workerBySession.has(session.key);
    });
    rows.sort((a, b) => (b.lastActivityAt ?? 0) - (a.lastActivityAt ?? 0));
    return rows.slice(0, 24);
  }, [active, slotted, listed, listMeta, review, teams.index.workerBySession]);

  const readAll = useCallback(() => { void markSeen({ all: true }).catch(() => undefined); }, []);
  const recordVisibleOrder = useCallback((keys: CliSessionKey[]) => { visibleOrder.current = keys; }, []);
  const newSession = useCallback((deviceId: string, cwd?: string) => create({ deviceId, cwd }, true), [create]);
  const hideProjectSessions = useEventCallback((_device: string, projectSessions: readonly CliSessionView[], hidden: boolean) =>
    hideMany(projectSessions, hidden));
  const listActions = useMemo<WorkbenchActions>(() => ({
    fork: (session, title) => runWorkbenchAction("fork", session, { title }),
    rename: async (session, row, title) => { await runWorkbenchAction("rename", session, { title, row }); },
    archive: async (session, row, archived) => {
      if (archived || session.archived || row?.archived) {
        await runWorkbenchAction(archived ? "archive" : "restore", session, { row });
      }
      if (!archived && session.hidden) await hide(session, false);
    },
    remove: async (session, row) => { await runWorkbenchAction("delete", session, { row }); },
  }), [runWorkbenchAction, hide]);
  const timelineSelected = !showingSettings && selection === "timeline" && !creating;
  const tasksSelected = !showingSettings && selection === "tasks" && !creating;
  const waiting = useMemo(() => !review && canViewTimeline
    ? sessions.filter(s => s.online && !s.hidden && s.state === "waiting").length : 0, [review, canViewTimeline, sessions]);
  const listTimeline = useMemo(() => review || !canViewTimeline ? undefined : {
    open: () => { didSelect.current = true; setCreating(null); setSelectedKey("timeline"); setMobileView("pane"); onExitSettings?.(); },
    waiting, selected: timelineSelected,
  }, [review, canViewTimeline, waiting, timelineSelected, setMobileView, onExitSettings]);
  const listTasks = useMemo(() => review ? undefined : {
    open: () => { didSelect.current = true; setCreating(null); setPeek(null); setSelectedKey("tasks"); setMobileView("pane"); onExitSettings?.(); },
    count: openTaskCount, selected: tasksSelected,
  }, [review, openTaskCount, tasksSelected, setMobileView, onExitSettings]);

  if (!active) return null;

  const hasGroups = devices.length > 0 || launcher.launches.length > 0 || sessions.some((session) => !pendingRemoval.has(session.key));
  const reading = !loaded && !hasGroups && !error ? (status === "connecting" ? "正在连接" : "正在读取…") : undefined;
  const list = (
      <SessionList
        searchRef={searchRef}
        active={listVisible}
        syncWhileHidden={listForkPending}
        onForkPendingChange={setListForkPending}
        back={listBack}
        groups={groups}
        attention={attention}
        onCancelDispatch={confirmCancelDispatch}
        onReadAll={readAll}
        onVisibleOrder={recordVisibleOrder}
        emptyMessage={reading ?? (!hasGroups && !error ? "还没有电脑接入" : undefined)}
        selectedKey={showingSettings || creating ? null : selectedKey}
        timeline={listTimeline}
        tasks={listTasks}
        pending={pending}
        waitingLines={waitingLines}
        workbench={review ? undefined : listMeta}
        teams={teams.index}
        onWorkbenchAction={review ? undefined : listActions}
        onSelect={select}
        onPeek={openPeek}
        onPin={pin}
        canSpacePeek={canSpacePeek}
        reloadSessions={reload}
        onNew={newSession}
        onHideProjectSessions={hideProjectSessions}
        onCreate={openComposer}
      />
  );

  const compactList = (
    <div className="rail-session-list" role="list" aria-label="最近会话">
      {compactRailSessions.map((session) => {
        const meta = listMeta.get(session.key);
        const label = listTitle(session, teamSessionTitle(teams.index, session.key, meta?.title));
        const asked = pending.get(session.key) ?? 0;
        const baseTone = asked > 0 ? "waiting" : sessionTone(session);
        const isSelected = !showingSettings && !creating && selectedKey === session.key;
        const statusText = asked > 0 ? `等你处理 ${asked}` : sessionStatusLabel(session);
        const dotTone = baseTone === "running" || baseTone === "waiting" || baseTone === "offline" ? baseTone : "idle";
        return (
          <button
            key={session.key}
            type="button"
            className={`rail-session-btn ${isSelected ? "is-selected" : ""}`}
            aria-label={label}
            aria-current={isSelected ? "true" : undefined}
            title={statusText ? `${label} · ${statusText}` : label}
            onClick={() => select(session.key)}
          >
            <span className={`na-engine ${session.engine}`} data-tone={baseTone}>
              <HarnessMark agentId={session.engine} size="md" />
            </span>
            {dotTone !== "idle" ? <i className="rail-session-dot" data-tone={dotTone} aria-hidden="true" /> : null}
          </button>
        );
      })}
    </div>
  );
  // the list is rendered in exactly one place: the app sidebar on wide screens, its own column otherwise
  const sidebarNode = typeof sidebar === "function" ? sidebar({ list: slotted ? list : null, compactList: slotted ? compactList : null, onCreate: openComposer }) : sidebar;
  const showDirectoryHeader = !showingSettings && !sidebarList && mobileView === "list";
  // A pinned session opens the right-hand workspace even with nothing selected in the main pane.
  const showSideWorkspace = Boolean(sideChats.selected && !creating && (selected || sideChats.selected.pinned));
  const showPastePreview = Boolean(pastePreview);
  const sideOpen = showSideWorkspace || showPastePreview;
  return (
    <CliSessionActionsContext.Provider value={sessionActions}>
    <div className="workspace-stage na-stage" data-shell={desktop?.mode === "client" ? "1" : "0"} data-dark={dark ? "1" : "0"}>
      <WorkspaceFrame className="cli-app" data-dark={dark ? "1" : "0"} data-theme="studio"
        sidebar={sidebarNode} collapsed={collapsed} resizable={slotted} data-right="closed" data-page={showingSettings ? "settings" : "cli"}
        data-mobile={mobileView} data-list={slotted ? "sidebar" : undefined}>
        <main className="cli-main">
          {showingSettings ? settingsView : <>
          {showDirectoryHeader && <header className="workspace-brand na-workspace-status">
            <div className="na-directory-brand"><PlushTabMark variant="agent" size={32}/><strong>NexAgent</strong></div>
          </header>}
          {!review && paused && <div role="status" className="cli-banner cli-pause-banner">
            <span>已暂停所有自动派活、协作和自动续跑，你自己发的消息不受影响。</span>
            <button type="button" className="text-button" disabled={pauseBusy} onClick={() => void togglePause(false)}>恢复</button>
          </div>}
          <CliFileOpenContext.Provider value={openFile}>
          <TeamDevicesContext.Provider value={devices}>
          <TeamLiveRunsContext.Provider value={teams.index.runsByLead}>
          <ExecutionDock.Provider value={executionDockValue}>
          <div className="cli-body" ref={bodyRef} data-side={sideOpen?(showPastePreview||sideFile?"file":"open"):undefined}
            data-side-sized={sideOpen && sideWidth ? "1" : undefined} data-resizing={resizing || undefined}
            style={sideWidth ? {"--na-side-w":sideWidth+"px"} as import("react").CSSProperties : undefined}>
            {slotted ? null : <aside ref={sideRef} className="cli-side glass" aria-label="会话目录" aria-busy={!loaded} inert={!sidebarList && mobileView === "pane"} onScroll={(event) => { if (listVisibleRef.current && event.currentTarget.clientHeight > 0) sideScrollTopRef.current = event.currentTarget.scrollTop; }}>{list}</aside>}
            <div className="cli-content glass" inert={mobileExecution}>
              {!review && !creating && (selection === "tasks" || fromBoard) && (
                <TaskBoard key={accountScope} suspended={fromBoard || (!sidebarList && mobileView === "list")}
                  stream={stream} sessions={sessions} titleOf={sessionDisplayTitle} onSelect={openBoardSession}
                  onPeek={openPeek} onPin={pin} onBack={() => setMobileView("list")} settings={<SupervisionPanel/>}
                  paused={paused} pauseBusy={pauseBusy} onTogglePause={togglePause}
                  storageScope={accountScope} permissionDetail={permissionDetail} requestFor={requestFor}
                  onOpenWaitingItem={onOpenWaitingItem ? (item, opener) => onOpenWaitingItem(item, item.requestId ? requestFor(item.sessionKey, item.requestId) : undefined, opener) : undefined}
                  onAnswerRequest={answer} />
              )}
              {creating ? (
                <NewSessionComposer
                  key={creating.id}
                  devices={devices}
                  initialDeviceId={creating.deviceId}
                  initialCwd={creating.cwd}
                  resume={creating.resume}
                  onFormChange={keepNewSessionForm}
                  recents={recentFor}
                  source={dirSource}
                  calendarDays={workspaceTelemetry.overview?.calendar}
                  streakDays={workspaceTelemetry.overview?.summary?.currentStreakDays}
                  onOpenStatsDate={onOpenStatsDate}
                  onInspectPaste={inspectPaste}
                  onShowDirectory={() => setMobileView("list")}
                  onManageAccounts={review ? undefined : (deviceId, authAccountId) => setManagingAccounts({ deviceId, authAccountId })}
                  onLaunch={(request) => {
                    newSessionForm.current = null;
                    setPastePreview(null);
                    const keepFocus = Boolean(document.activeElement?.matches("textarea"));
                    select(launcher.launch(request).key, keepFocus);
                  }}
                />
              ) : !review && selection === "tasks" ? null : canViewTimeline && selection === "timeline" ? (
                <TimelinePane stream={stream} names={timelineNames} onModelSettings={onModelSettings} onSelect={select} onBack={() => setMobileView("list")} />
              ) : paneSession ? (() => {
                const selectedWorker = teams.index.workerBySession.get(paneSession.key);
                const selectedLead = selectedWorker ? sessions.find((entry) => entry.key === selectedWorker.run.leadKey) : undefined;
                const leadTitle = selectedLead ? (listMeta.get(selectedLead.key)?.title || sessionTitle(selectedLead)) : selectedWorker?.run.title;
                const selectedTeamRuns = teams.index.runsByLead.get(paneSession.key);
                const selectedDevice = devices.find((d) => d.id === paneSession.deviceId);
                const canBranchReply = canForkCliSession(paneSession, selectedDevice);
                return (
                <SelectedSessionPaneHost
                  key={logicalPaneKey(paneSession.key)}
                  paneSession={paneSession}
                  notificationNonce={notificationOpen?.key === paneSession.key ? notificationOpen.nonce : undefined}
                  rawPaneAttention={paneAttention}
                  selectedDevice={selectedDevice}
                  selectedWorker={selectedWorker}
                  selectedTeamRuns={selectedTeamRuns}
                  leadTitle={leadTitle}
                  meta={listMeta.get(paneSession.key)}
                  title={teamSessionTitle(teams.index, paneSession.key, listMeta.get(paneSession.key)?.title) || (paneSession.title.trim() ? undefined : launcher.echo(paneSession.key)?.text.split("\n")[0])}
                  bots={bots}
                  onOpenBot={onOpenBot}
                  onCancelDispatch={confirmCancelDispatch}
                  reportDraft={!!attention && status === "open"}
                  review={Boolean(review)}
                  launching={launching}
                  statusConnected={status === "open"}
                  waitingSynced={waitingSynced && !pendingKeys?.includes(launching?.target ?? paneSession.key)}
                  retryWaiting={pendingKeys?.includes(launching?.target ?? paneSession.key) ? retryWaiting : undefined}
                  dark={dark}
                  paneVisible={paneVisible}
                  transcriptPaneVisible={transcriptPaneVisible}
                  canSidePane={canSide(paneSession)}
                  canBranchReply={canBranchReply}
                  canOpenFloat={Boolean(openFloat && !launching && !isLaunchKey(paneSession.key) && !paneSession.hidden && !paneSession.archived && !listMeta.get(paneSession.key)?.archived)}
                  collapsedTabId={collapsedTab?.id}
                  sideCount={sideChats.selected || collapsedTab ? 0 : sideChats.tabs.filter(t=>t.id!==sideChats.executionId && !t.pinned).length}
                  stream={stream}
                  requests={requests.store.get(launching?.target ?? paneSession.key)}
                  answerError={requests.errors.get(launching?.target ?? paneSession.key)}
                  now={requests.now}
                  echo={launcher.echo(paneSession.key)}
                  onEchoSettled={launcher.clearEcho}
                  onBack={leavePane}
                  backLabel={returnLead ? "返回主会话" : fromBoard ? "返回任务" : undefined}
                  back={paneBack}
                  onSelectSession={openRelatedSession}
                  onTeamPause={teams.pause}
                  onTeamResume={teams.resume}
                  onTeamCancel={teams.cancel}
                  onTeamStopWorker={teams.stopWorker}
                  onTeamRetryWorker={teams.retryWorker}
                  onTeamAnswer={answer}
                  permissionDetail={permissionDetail}
                  requestFor={requestFor}
                  onOpenWaitingRequest={onOpenWaitingRequest}
                  workspaceTelemetry={workspaceTelemetry}
                  autoFocusComposer={paneSession.key === autoFocusKey}
                  onInspectPaste={inspectPaste}
                  sessionsByKeyRef={sessionsByKeyRef}
                  handlers={{
                    replaceSelection,
                    handleSwitchAccount,
                    openManageAccounts: (deviceId) => setManagingAccounts({ deviceId }),
                    openSide: (s, q, m) => sideChats.open(s, q, m),
                    restoreSide: (tabId) => sideChats.select(tabId),
                    openFloat,
                    answer,
                    clearAnswerError: requests.clearError,
                    dismissRequests: requests.dismiss,
                    forkCliSession,
                    retryLaunch: (id) => launcher.retry(id),
                    dismissLaunch: (id, target) => { launcher.dismiss(id); select(target); },
                    setActionError,
                  }}
                />
                );
              })() : (
                !reading && !error && !hasGroups ? <div className="cli-connect-empty" role="status">
                  <h2>把电脑接进来</h2>
                  <p>在电脑上安装 NexBot 客户端并登录同一个账号，电脑上的 Claude Code、Codex 会话会出现在这里。</p>
                  <div className="cli-connect-actions">
                    <a className="cli-connect-primary" href="https://bot.nexorai.com.cn/#platforms" target="_blank" rel="noreferrer">下载客户端</a>
                    {onDeviceSettings ? <button type="button" className="cli-connect-link" onClick={onDeviceSettings}>去设置里接入</button> : null}
                  </div>
                </div> : <div className="cli-placeholder" role="status">{reading && !collapsed ? null : reading ?? "选择一个会话"}</div>
              )}
            </div>
            {sideOpen && <aside className="na-side" data-execution={!showPastePreview && mobileExecution ? "page" : !showPastePreview && sideChats.execution ? "tab" : undefined} aria-label={showPastePreview ? "粘贴文本全文" : mobileExecution ? "执行详情" : "右侧工作区"}>
              <div className="na-side-resize" role="separator" aria-orientation="vertical" aria-label="调整右侧栏宽度" title="拖动调整宽度，双击恢复" tabIndex={0}
                onPointerDown={e=>{if(e.button!==0)return;e.currentTarget.setPointerCapture(e.pointerId);e.preventDefault();setResizing(true)}}
                onPointerMove={e=>{if(e.currentTarget.hasPointerCapture(e.pointerId))resizeSide(e.clientX)}}
                onPointerUp={e=>{e.currentTarget.releasePointerCapture?.(e.pointerId);setResizing(false);saveSideWidth()}}
                onPointerCancel={()=>{setResizing(false);saveSideWidth()}}
                onDoubleClick={()=>{setSideWidth(null);try{localStorage.removeItem(SIDE_WIDTH_KEY)}catch{}}}
                onKeyDown={e=>{
                  if(e.key!=="ArrowLeft"&&e.key!=="ArrowRight")return;
                  e.preventDefault();
                  const box=bodyRef.current?.getBoundingClientRect(),side=e.currentTarget.parentElement?.getBoundingClientRect();
                  if(!box||!side)return;
                  resizeSide(box.right-(side.width+(e.key==="ArrowLeft"?24:-24)));saveSideWidth();
                }}/>
              {showPastePreview && pastePreview ? (
                <PastedTextPreviewPane
                  card={pastePreview.card}
                  onExpand={pastePreview.onExpand}
                  onRemove={pastePreview.onRemove}
                  onClose={() => setPastePreview(null)}
                />
              ) : showSideWorkspace ? <>
              {mobileExecution ? <header className="na-execution-head">
                <button className="icon-button" type="button" aria-label="返回对话" onClick={collapseSide}><ArrowLeft size={18}/></button>
                <strong>执行详情</strong>
              </header> : <header className="na-side-tabs"><div className="na-tab-strip" role="tablist" aria-label="右侧工作区" onKeyDown={e=>{
                if(!(e.target instanceof HTMLButtonElement) || e.target.getAttribute("role")!=="tab")return;
                if(!["ArrowLeft","ArrowRight","Home","End"].includes(e.key))return;
                const tabs=Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]'));
                const index=tabs.indexOf(e.target);
                const next=e.key==="Home"?0:e.key==="End"?tabs.length-1:(index+(e.key==="ArrowRight"?1:-1)+tabs.length)%tabs.length;
                e.preventDefault();tabs[next].click();tabs[next].focus();
              }}>
                {sideChats.tabs.map(t => {
                  const active = t.id === sideChats.selected?.id;
                  return <div key={t.id} ref={active ? activeTab : undefined} className="na-chat-tab" data-active={active} data-pinned={t.pinned ? "1" : undefined}>
                    <button role="tab" tabIndex={active ? 0 : -1} aria-selected={active} onClick={() => { navGenRef.current += 1; sideChats.select(t.id); }} title={t.title}>
                      {t.id === sideChats.executionId ? <ListTree size={14}/> : t.pinned ? <Pin size={13}/> : t.page ? <CodeXml size={13}/> : t.file ? <FileText size={13}/> : <MessageSquare size={13}/>}
                      <span>{t.title}</span>
                    </button>
                    <button aria-label={t.pinned ? "取消固定：" + t.title : "关闭标签：" + t.title} title={t.pinned ? "取消固定" : undefined} disabled={t.id === sideDraft?.id && sideDraft.busy} onClick={() => { if (t.id === sideChats.selected?.id) navGenRef.current += 1; sideChats.close(t.id); }}><X size={12}/></button>
                  </div>;
                })}
              </div>{selected && canSide(selected) && <button aria-label="新建侧边聊天" title="新建侧边聊天" onClick={()=>void sideChats.open(selected,"","",true)}><Plus size={15}/></button>}
              <button type="button" className="na-side-hide" aria-label={windowsChrome || sideChats.execution ? "收起侧边栏" : "关闭侧边会话"}
                title="收起侧边栏" aria-expanded={windowsChrome || undefined} onClick={collapseSide}>
                {windowsChrome ? <PanelRightClose size={17}/> : <PanelLeftOpen size={15}/>}
              </button></header>}
              {sideChats.execution && <div className="na-execution-host" ref={setExecutionHost} />}
              {sideFile ? <FileTab key={sideFile.id} target={sideFile} session={sessions.find(s=>s.key===sideFile.key)}
                  deviceName={devices.find(d=>d.id===sessions.find(s=>s.key===sideFile.key)?.deviceId)?.name}
                  local={!!localDeviceId && sessions.find(s=>s.key===sideFile.key)?.deviceId===localDeviceId}
                  onOpenFile={(key,ref,external,base)=>external?openFile(key,base?{...ref,path:resolveFileRef(base,ref.path)}:ref,true):sideChats.openFile(key,ref,base)}
                  onTitle={title=>sideChats.titleFile(sideFile.id,title)}/>
                : side ? (() => {
                  const isPinned = Boolean(sideChats.selected?.pinned);
                  const sideDevice = devices.find(d => d.id === side.deviceId);
                  return (
                    <SessionPane
                      key={logicalPaneKey(side.key)}
                      session={side}
                      device={sideDevice}
                      attention={isPinned ? attention?.byKey.get(side.key) : undefined}
                      bots={isPinned ? bots : undefined}
                      onOpenBot={isPinned ? onOpenBot : undefined}
                      onCancelDispatch={isPinned ? confirmCancelDispatch : undefined}
                      reportDraft={isPinned && !!attention && status === "open"}
                      title={teamSessionTitle(teams.index, side.key, listMeta.get(side.key)?.title)}
                      stream={stream}
                      paneVisible={transcriptPaneVisible}
                      compact
                      workspaceTelemetry={workspaceTelemetry}
                      onBranchReply={canForkCliSession(side, sideDevice) ? (itemId, turnId) => forkCliSession(side, { itemId, ...(turnId ? { turnId } : {}) }) : undefined}
                      features={sideDevice?.cliAgents?.features}
                      onSideOpen={!isPinned && canSide(side) ? (q, m) => sideChats.open(side, q, m) : undefined}
                      onSelectSession={select}
                      onBack={() => { navGenRef.current += 1; sideChats.select(null); }}
                      onKeyChange={(next) => {
                        if (next !== side.key) paneKeyAliases.current.set(next, paneKeyAliases.current.get(side.key) ?? side.key);
                        sideChats.changeSession(next, side.key);
                      }}
                      requests={requests.store.get(side.key)}
                      waitingSynced={waitingSynced && !pendingKeys?.includes(side.key)}
                      retryWaiting={pendingKeys?.includes(side.key) ? retryWaiting : undefined}
                      now={requests.now}
                      onAnswer={(id, d, a, al) => answer(side.key, id, d, a, al)}
                      onDismissRequests={(ids) => requests.dismiss(side.key, ids)}
                    />
                  );
                })()
                : sideDraft && <SideDraftComposer key={sideDraft.id} session={sideDraft.source} features={devices.find(d => d.id===sideDraft.source.deviceId)?.cliAgents?.features}
                  draft={{...sideDraft,busy:sideDraft.busy||sideDraft.sent,configure:(model,effort)=>sideChats.patch(sideDraft.id,{model,effort})}}
                  onSend={(text, _delivery, _retry, ranges)=>sideChats.send(sideDraft,text,ranges)} onInterrupt={async()=>{}}/>}
              </> : null}
            </aside>}
          </div>
          </ExecutionDock.Provider>
          </TeamLiveRunsContext.Provider>
          </TeamDevicesContext.Provider>
          </CliFileOpenContext.Provider>
          {status === "closed" && <span className="cli-link-state" role="status">连接已断开</span>}
          {readOnlyBanner ? <div style={{ padding: "8px 16px 12px" }}>{readOnlyBanner}</div> : null}
          {actionError && <div role="alert" className="cli-banner">
            {actionError}
            <button type="button" className="text-button" onClick={() => setActionError("")}>关闭</button>
          </div>}
          {error && <div role="alert" className="cli-banner">
            {error}
            <button type="button" className="text-button" onClick={() => { setError(""); void reload(); }}>重新加载</button>
          </div>}
          {showDirectoryHeader && directoryFooter && <div className="na-directory-footer">{directoryFooter}</div>}
          </>}
        </main>
      </WorkspaceFrame>
      {dispatchCancel && <ConfirmDialog open
        title="取消派活"
        description={dispatchCancel.title ? `取消派活「${dispatchCancel.title}」？` : "取消当前派活？"}
        onClose={() => setDispatchCancel(null)} onConfirm={() => runCancelDispatch(dispatchCancel.id)}/>}
      {!showingSettings && peek && peekSession ? (() => {
        const peekRun = teams.index.activeRunByLead.get(peekSession.key);
        const peekTeamCounts = peekRun && isRunLive(peekRun.status)
          ? activeWorkingWorkers(peekRun, new Map(sessions.map(entry => [entry.key, entry])), pending)
          : null;
        const peekCanPin = canPin && !peekSession.archived && !peekSession.hidden && !listMeta.get(peekSession.key)?.archived;
        return (
          <SessionPeek
            session={peekSession}
            title={sessionDisplayTitle(peekSession.key)}
            anchor={peek.anchor}
            stream={stream}
            attention={attention?.byKey.get(peekSession.key)}
            bots={bots}
            requests={requests.store.get(peekSession.key)}
            now={requests.now}
            teamCounts={peekTeamCounts}
            dark={dark}
            onOpen={mobileView !== "pane" || creating || sidebarList ? select : selection === "tasks" ? openBoardSession : openRelatedSession}
            onPin={peekCanPin ? pinSession : undefined}
            onClose={closePeek}
          />
        );
      })() : null}
      {managingAccounts ? (() => {
        const targetDevice = devices.find((d) => d.id === managingAccounts.deviceId);
        if (!targetDevice) return null;
        return (
          <AccountManagerDialog
            deviceId={targetDevice.id}
            deviceName={targetDevice.name}
            isCurrentDevice={!!localDeviceId && localDeviceId === targetDevice.id}
            initialAccounts={targetDevice.accounts}
            stream={stream}
            initialAuthAccountId={managingAccounts.authAccountId}
            onClose={() => setManagingAccounts(null)}
          />
        );
      })() : null}
      {confirmSwitch ? (
        <div className="na-acc-backdrop" onClick={() => { if (!switchingAccount) setConfirmSwitch(null); }}>
          <div className="na-acc-dialog" role="dialog" aria-modal="true" aria-label="切换账号">
            <header className="na-acc-head">
              <h2>切换账号</h2>
            </header>
            <div className="na-acc-body">
              <div className="na-acc-card-sub">
                {confirmSwitch.reason === "handoff_start_unknown"
                  ? `上次切换的启动结果待确认，放弃并切换到「${confirmSwitch.accountName}」？待发消息将保留，若原进程稍后启动将自动停止并隐藏。`
                  : `停止当前回复并切换到「${confirmSwitch.accountName}」？`}
              </div>
              <div className="na-acc-foot">
                <button type="button" className="na-acc-btn" disabled={switchingAccount} onClick={() => setConfirmSwitch(null)}>取消</button>
                <button
                  type="button"
                  className="na-acc-btn is-primary"
                  disabled={switchingAccount}
                  onClick={() => {
                    const target = sessions.find((s) => s.key === confirmSwitch.key);
                    if (target) {
                      void handleSwitchAccount(target, confirmSwitch.accountId, true, confirmSwitch.expectedStartOpId);
                    } else {
                      setConfirmSwitch(null);
                      setActionError("会话状态已变化，已刷新列表");
                      void reload();
                    }
                  }}
                >
                  {switchingAccount ? "切换中…" : (confirmSwitch.reason === "handoff_start_unknown" ? "放弃并切换" : "停止并切换")}
                </button>
              </div>
            </div>
          </div>
        </div>
      ) : null}
      {overlay}
    </div>
    </CliSessionActionsContext.Provider>
  );
}
