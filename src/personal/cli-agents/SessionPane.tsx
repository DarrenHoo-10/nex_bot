import { userErrorText } from "../../lib/http-errors";
// One open session: header, transcript, and composer. The composer talks to
// the workbench contracts: sends carry idempotency ids, a running session
// queues or steers, stopping pauses the outbox in Core, and edit-and-resend
// records the revised message.
import { createContext, memo, useCallback, useContext, useEffect, useId, useMemo, useRef, useState } from "react";
import { ArrowLeft, CornerUpLeft, GitBranch, MessageSquare, Network, PanelRightOpen, PictureInPicture2, RotateCcw, SquareTerminal, X } from "lucide-react";
import { SegmentedControl } from "../ui/motion";
import { useModalFocus } from "../ui/modal-layer";
import { TerminalView } from "./TerminalView";
import { terminalLabels } from "./terminal-i18n";
import { useSessionView, type SessionView } from "./session-view";
import { ConversationActionButton } from "../components/ConversationActionButton";
import { HarnessMark } from "./tokendance/HarnessMark";
import { CLI_OUTDATED_TEXT, isHiddenQueueCommand, type ClaudeSessionSettings, canCompactSession, cliPermissionLabel, cliPermissionModes, cliQuestionToSteer, summarizeUserMessage, type CliDeviceView, type CliItem, type CliAnswerDecision, type CliLaunchOptions, type CliPermissionMode, type CliPasteRange, type CliSessionKey, type CliSessionTelemetry, type CliSessionView } from "../../../shared/cli-agents";
import { isLaunchKey } from "./launch-key";
import { CliApiError, cliErrorText, compactSession, continueSession, editQueued, interruptSession, resumeQueue, sendMessage, steerQueued, stopSession, withdrawQueued, type CliQueue, type CliQueueEntry, type SendRetry } from "./api";
import { useReview } from "./WorkbenchReview";
import { useNotes } from "./use-notes";
import {getApplied,getLaunch,getPermission,saveApplied,saveLaunch,savePermission,transferGoal,type AttachmentPreview,type PermissionChoice} from "./composer-additions";
import { Composer, deliveryNote, type LaunchChoice } from "./Composer";
import { composeTelemetry, useSessionTurnMetrics, type WorkspaceTelemetryState } from "./composer-telemetry";
import type { LaunchEcho } from "./use-launches";
import { cardState, shownCards, type RequestRecord } from "./requests";
import { RequestCard } from "./RequestCard";
import { formatAgentSessionMeta } from "./waiting-queue";
import { AGENT_LABEL, askedSession, composerMode, sessionStatusLabel, sessionTitle, sessionTone, terminalBlocker } from "./session-model";
import type { CliStream } from "./stream";
import { SessionInfoCard } from "./SessionInfoCard";
import { guideTail, hasNewAgentItem, settlePending, trackGuideStream, type GuideMessage, type PendingSend } from "./transcript";
import { TranscriptView } from "./TranscriptView";
import { QueueTray } from "./QueuedMessage";
import { isOutgoingQueueEntry, isVisibleQueueEntry, useCliQueue } from "./use-queue";
import { addBackStep } from "../android-back";
import { submitSheetAnswer, uncertainText, useSheetLock, useSheetMachine } from "./use-waiting-queue";
import { usePhoneWidth } from "./use-phone-width";
import { TeamPanel, type TeamPanelProps } from "./TeamPanel";
import { isRunLive, isWorkerWorking, TEAM_WORKER_STATUS_LABEL, visibleTeamWorkers, type CliTeamRunView, type TeamWorkerBinding } from "./team";
import type { BackStep } from "../android-back";
import type { CliAttentionView } from "./attention";
import { SessionDispatch, type DispatchActions } from "./SessionDispatch";
import type { PastedTextCard } from "../paste-cards";

export interface SessionPaneProps extends DispatchActions {
  session: CliSessionView;
  attention?: CliAttentionView;
  onOpenBot?(botId: string): void;
  reportDraft?: boolean;
  device?: CliDeviceView;
  stream: CliStream;
  /** a continued session gets a new key */
  onKeyChange(key: CliSessionKey): void;
  onBack(): void;
  backLabel?: string;
  /** Android's back gesture: the workspace panel closes first, then a message being edited */
  back?: BackStep;
  /** this session's request cards */
  requests?: readonly RequestRecord[];
  now?: number;
  waitingSynced?: boolean;
  retryWaiting?: () => void;
  onAnswer?(id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean): Promise<unknown>;
  /** persists dismissal of lapsed cards in the workspace store across session switches */
  onDismissRequests?(ids: readonly string[]): void;
  onBranchReply?(itemId: string, turnId?: string): void | Promise<void>;
  onSideOpen?(quote?:string,message?:string):Promise<void>;
  /** Only the main session owns a terminal, never a side chat or a floating window. */
  terminal?: { connected: boolean; dark: boolean; visible: boolean };
  /** False while the pane is kept mounted behind the mobile directory or an inactive workspace. */
  paneVisible?: boolean;
  notificationNonce?: number;
  onTerminalOpen?(launch?: CliLaunchOptions): void | Promise<{ key: CliSessionKey; permissions?: CliPermissionMode; applied?: boolean } | void>;
  onSideRestore?():void;
  /** side chats of this session that are not showing: a button brings the panel back */
  sideCount?:number;
  compact?:boolean;
  onOpenFloat?(): void;
  onFloatSent?(): void;
  /** the display name Core keeps for the session (renames, "（fork）"), over the CLI's own title */
  title?:string;
  /** what the session's computer supports */
  features?: readonly string[];
  /** the first message of a session just started from NexAgent, until its records hold it */
  echo?: LaunchEcho;
  /** called once the session's records hold the launch echo so it is not kept in memory */
  onEchoSettled?(key: CliSessionKey): void;
  /** a session still being started: how far it got, in place of the session's own state */
  status?: string;
  /** a start or first message that failed, with a retry */
  startFailure?: { error: string; onRetry(): void; onDismiss(): void };
  /** collaboration runs led by this session (active first, then historical) */
  teamRuns?: readonly CliTeamRunView[];
  /** present when this session is a worker spawned by a lead session */
  workerBinding?: TeamWorkerBinding;
  /** display title of the lead session, for the worker's back-to-lead header bar */
  leadTitle?: string;
  onSelectSession?(key: CliSessionKey): void;
  onTeamPause?(runId: string): Promise<void>;
  onTeamResume?(runId: string): Promise<void>;
  onTeamCancel?(runId: string): Promise<void>;
  onTeamStopWorker?(runId: string, workerName: string): Promise<void>;
  onTeamRetryWorker?: TeamPanelProps["onRetryWorker"];
  onTeamRefresh?: TeamPanelProps["onHandoffDone"];
  permissionDetail?: TeamPanelProps["permissionDetail"];
  requestFor?: TeamPanelProps["requestFor"];
  onOpenWaitingRequest?: TeamPanelProps["onOpenWaitingRequest"];
  onTeamAnswer?: TeamPanelProps["onAnswer"];
  workspaceTelemetry?: WorkspaceTelemetryState;
  hideCompanions?: boolean;
  /** Keep the composer focused when opening right after a new-session send. */
  autoFocusComposer?: boolean;
  /** Opens a pasted long-text card in the right-side preview window. */
  onInspectPaste?(card: PastedTextCard, onExpand: () => void, onRemove: () => void): void;
  activeAccountId?: string;
  hasPendingHandoff?: boolean;
  onSwitchAccount?(accountId: string): void;
  onManageAccounts?(): void;
}

const NO_REQUESTS: readonly RequestRecord[] = [];
const NO_ITEMS: CliItem[] = [];
export { settlePending, type PendingSend };

function sameSessionTelemetry(a?: CliSessionTelemetry, b?: CliSessionTelemetry): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.liveTps === b.liveTps && a.medianTps === b.medianTps && a.meanTps === b.meanTps
    && a.p99Tps === b.p99Tps && a.ttftMs === b.ttftMs && a.streaming === b.streaming
    && a.sampleCount === b.sampleCount;
}

function isTailTurnRunning(items: readonly CliItem[]): boolean {
  const tailTurn = items.at(-1)?.turnId;
  if (!tailTurn) return false;
  let first = items.length - 1;
  while (first > 0 && items[first - 1]!.turnId === tailTurn) first--;
  return items[first]?.turnInfo?.state === "running";
}

/** Live team runs (with volatile elapsedMs/tokens/context stats) consumed only while TeamPanel is open. */
export const TeamLiveRunsContext = createContext<ReadonlyMap<CliSessionKey, readonly CliTeamRunView[]> | null>(null);
/** All connected/known devices consumed only while TeamPanel is open so remote workers resolve their own target device. */
export const TeamDevicesContext = createContext<readonly CliDeviceView[] | null>(null);

function LiveTeamPanel({ leadKey, fallbackRuns, ...props }: { leadKey: CliSessionKey; fallbackRuns: readonly CliTeamRunView[] } & Omit<TeamPanelProps, "runs">) {
  const liveMap = useContext(TeamLiveRunsContext);
  const liveDevices = useContext(TeamDevicesContext);
  const runs = liveMap?.get(leadKey) ?? fallbackRuns;
  return <TeamPanel runs={runs} {...props} devices={props.devices ?? liveDevices ?? undefined} />;
}

function SessionPaneImpl({ session, device, stream, attention, bots, onOpenBot, onCancelDispatch, reportDraft, onKeyChange, onBack, backLabel = "返回会话列表", back, waitingSynced = true, retryWaiting, requests = NO_REQUESTS, now = Date.now(), onAnswer, onDismissRequests, onBranchReply, onSideOpen, terminal, paneVisible = true, notificationNonce, onTerminalOpen, onSideRestore, sideCount = 0, compact, onOpenFloat, onFloatSent, title, features, echo, onEchoSettled, status, startFailure, teamRuns, workerBinding, leadTitle, onSelectSession, onTeamPause, onTeamResume, onTeamCancel, onTeamStopWorker, onTeamRetryWorker, onTeamRefresh, onTeamAnswer, permissionDetail, requestFor, onOpenWaitingRequest, workspaceTelemetry, hideCompanions, autoFocusComposer, onInspectPaste, activeAccountId, hasPendingHandoff, onSwitchAccount, onManageAccounts }: SessionPaneProps) {
  const review=useReview();
  const details=review?.records[session.key];
  const heading=summarizeUserMessage(details?.title||title?.trim()||"")||sessionTitle(session);
  const [workspaceOpen,setWorkspaceOpen]=useState(false);
  const [teamOpen,setTeamOpen]=useState(false);
  const labels = terminalLabels();
  const terminalAvailable = !!terminal && !terminalBlocker(session, hasPendingHandoff);
  const closePanels = useCallback(() => {
    setWorkspaceOpen(false);
    setTeamOpen(false);
  }, []);
  const { view, mounted, select: changeView, shortcut } = useSessionView(session.key, terminalAvailable, !!terminal?.visible, closePanels,
    hasPendingHandoff ? prepareTerminal : undefined);
  const inTerminal = view === "terminal";
  const workspaceId=useId();
  const teamPanelId=useId();
  const workspaceToggle=useRef<HTMLButtonElement>(null);
  const workspaceLayer=useRef<HTMLDivElement>(null);
  const teamToggle=useRef<HTMLButtonElement>(null);
  const teamLayer=useRef<HTMLDivElement>(null);
  useEffect(()=>{
    if(!workspaceOpen)return;
    const closeOutside=(event:MouseEvent)=>{
      const clicked=event.composedPath();
      if(!clicked.some(target=>target===workspaceLayer.current||target===workspaceToggle.current))setWorkspaceOpen(false);
    };
    document.addEventListener("click",closeOutside,true);
    return ()=>document.removeEventListener("click",closeOutside,true);
  },[workspaceOpen]);
  useEffect(()=>{
    if(!teamOpen)return;
    const closeOutside=(event:MouseEvent)=>{
      const clicked=event.composedPath();
      if(!clicked.some(target=>target===teamLayer.current||target===teamToggle.current))setTeamOpen(false);
    };
    document.addEventListener("click",closeOutside,true);
    return ()=>document.removeEventListener("click",closeOutside,true);
  },[teamOpen]);
  useEffect(()=>{
    if(!teamOpen&&!workspaceOpen)return;
    const onKeyDown=(event:KeyboardEvent)=>{
      // A menu or dialog above the panel takes Escape first.
      if(event.key!=="Escape"||event.defaultPrevented||event.isComposing)return;
      event.preventDefault();
      const toggle=teamOpen?teamToggle.current:workspaceToggle.current;
      setTeamOpen(false);setWorkspaceOpen(false);
      toggle?.focus({preventScroll:true});
    };
    document.addEventListener("keydown",onKeyDown);
    return ()=>document.removeEventListener("keydown",onKeyDown);
  },[teamOpen,workspaceOpen]);
  // Pending annotations stay local to this client until sent.
  const {notes,update:updateNotes}=useNotes(session.key);
  const composerInput = useRef<HTMLTextAreaElement>(null);
  // Only a local annotation action should move focus. Loading saved notes must not.
  const changeTranscriptNotes = useCallback((next: typeof notes) => {
    updateNotes(next);
    composerInput.current?.focus({ preventScroll: true });
  }, [updateNotes]);
  const [branching, setBranching] = useState(false);
  const [branchError, setBranchError] = useState("");
  useEffect(() => { setBranching(false); setBranchError(""); }, [session.key]);
  const onBranchReplyRef = useRef(onBranchReply);
  onBranchReplyRef.current = onBranchReply;
  const hasBranchReply = Boolean(onBranchReply);
  const handleBranchReply = useMemo(() => (hasBranchReply ? async (itemId: string, turnId?: string) => {
    if (branching) return;
    setBranching(true);
    setBranchError("");
    try {
      await onBranchReplyRef.current?.(itemId, turnId);
    } catch (cause) {
      setBranchError(cause instanceof Error && cause.message ? cause.message : "分支会话启动失败");
    } finally {
      setBranching(false);
    }
  } : undefined), [hasBranchReply, branching]);
  const onSideOpenRef = useRef(onSideOpen);
  onSideOpenRef.current = onSideOpen;
  const hasSideOpen = Boolean(onSideOpen);
  const handleSideOpen = useMemo(
    () => (hasSideOpen ? (quote?: string, message?: string) => onSideOpenRef.current?.(quote, message) ?? Promise.resolve() : undefined),
    [hasSideOpen],
  );
  // Keep latest transcript items in a ref so streaming deltas do not rerender SessionPane and Composer.
  const itemsRef = useRef<CliItem[]>(NO_ITEMS);
  const [, bumpInfoItems] = useState(0);
  const [tailTurnRunning, setTailTurnRunning] = useState(false);
  const workspaceOpenRef = useRef(workspaceOpen);
  workspaceOpenRef.current = workspaceOpen;
  const engineRef = useRef(session.engine);
  engineRef.current = session.engine;
  const paneVisibleRef = useRef(paneVisible);
  paneVisibleRef.current = paneVisible;
  const pendingStreamTelemetryRef = useRef<{ key: CliSessionKey; value?: CliSessionTelemetry } | null>(null);
  const [streamTelemetry, setStreamTelemetry] = useState<{ key: CliSessionKey; value?: CliSessionTelemetry } | null>(null);
  const [streamSuggestion, setStreamSuggestion] = useState<{ key: CliSessionKey; text: string; id?: string; turnId?: string } | null>(null);
  useEffect(() => {
    pendingStreamTelemetryRef.current = null;
    setStreamTelemetry(prev => (prev === null ? prev : null));
    setStreamSuggestion(prev => (prev === null ? prev : null));
    return stream.on((event) => {
      if (event.type === "status") {
        if (event.status !== "open") setStreamSuggestion(prev => (prev === null ? prev : null));
        return;
      }
      if (event.type !== "message") return;
      if (event.message.type === "suggestion" && event.message.key === session.key) {
        const nextText = event.message.text;
        if (!nextText) {
          setStreamSuggestion(prev => (prev === null ? prev : null));
        } else {
          const next = {
            key: session.key,
            text: nextText,
            ...(event.message.id ? { id: event.message.id } : {}),
            ...(event.message.turnId ? { turnId: event.message.turnId } : {}),
          };
          setStreamSuggestion(prev => (
            prev?.key === next.key &&
            prev.text === next.text &&
            prev.id === next.id &&
            prev.turnId === next.turnId
              ? prev
              : next
          ));
        }
        return;
      }
      if (event.message.type !== "telemetry" || event.message.key !== session.key) return;
      const next = { key: session.key, value: event.message.telemetry };
      if (!paneVisibleRef.current) {
        pendingStreamTelemetryRef.current = next;
        return;
      }
      setStreamTelemetry(prev => (prev?.key === session.key && sameSessionTelemetry(prev.value, next.value) ? prev : next));
    });
  }, [stream, session.key]);
  useEffect(() => {
    if (!paneVisible) return;
    const pendingTelemetry = pendingStreamTelemetryRef.current;
    if (!pendingTelemetry || pendingTelemetry.key !== session.key) return;
    pendingStreamTelemetryRef.current = null;
    setStreamTelemetry(prev => (prev?.key === session.key && sameSessionTelemetry(prev.value, pendingTelemetry.value) ? prev : pendingTelemetry));
  }, [paneVisible, session.key]);
  const effectiveTelemetry = streamTelemetry?.key === session.key ? streamTelemetry.value : session.telemetry;
  const { metrics: turnMetrics, noteSend: noteTurnSend, observe: observeTurnItems } = useSessionTurnMetrics(session.key, session.state, NO_ITEMS, effectiveTelemetry);
  const [celebrateNonce, setCelebrateNonce] = useState(0);
  const prevStateRef = useRef(session.state);
  useEffect(() => {
    const prev = prevStateRef.current;
    prevStateRef.current = session.state;
    if (session.state === "running") {
      setStreamSuggestion(current => (current === null ? current : null));
    }
    if (prev === "running" && session.state === "idle") {
      setCelebrateNonce((n) => n + 1);
      workspaceTelemetry?.refresh();
    }
  }, [session.state, workspaceTelemetry]);
  const cacheHitRate = session.context?.cacheHitRate;
  // The request-card clock can stay fixed for hours. Quota samples refresh independently.
  const telemetry = useMemo(
    () => (compact && !workspaceTelemetry ? undefined : composeTelemetry(workspaceTelemetry, turnMetrics, {
      engine: session.engine,
      deviceId: session.deviceId,
      context: cacheHitRate === undefined ? undefined : { used: 0, cacheHitRate },
      telemetry: effectiveTelemetry,
      online: session.online,
      state: session.state,
    })),
    [compact, workspaceTelemetry, turnMetrics, session.engine, session.deviceId, cacheHitRate, effectiveTelemetry, session.online, session.state],
  );
  const [uploadPreview, setUploadPreview] = useState<(AttachmentPreview & { id: string }) | null>(null);
  const uploadId = useRef<string | undefined>(undefined);
  // handled cards show their outcome for a moment, then leave the space above the box;
  // pending requests are presented strictly one at a time in FIFO order
  // A lapsed request stays until it is retried, dismissed, or the next message makes it moot (§11).
  const cards = shownCards(requests, now);
  const dismissLapsed = () => {
    const lapsed = cards.filter((record) => cardState(record, now) === "expired").map((record) => record.view.id);
    if (lapsed.length) onDismissRequests?.(lapsed);
  };
  const pendingCards = cards.filter((record) => cardState(record, now) === "pending");
  const visibleCards = pendingCards.length > 0
    ? [pendingCards[0]!, ...cards.filter((record) => cardState(record, now) !== "pending" && record.view.kind === "secret-reveal")]
    : cards;
  const isModalRequest = (record: RequestRecord) =>
    cardState(record, now) === "pending" && record.view.kind !== "secret-fill" && record.view.kind !== "secret-reveal";
  const phone = usePhoneWidth();
  const sessionItems = (waitingSynced ? pendingCards : []).map(record => ({
    id: record.view.id, createdAt: record.view.createdAt, record,
    inline: isModalRequest(record), needsContent: false,
  }));
  const modal = useSheetMachine(session.key, sessionItems, () => waitingSynced,
    requests.filter(record => record.closed && !record.inferredGone).map(record => record.view.id), true);
  const { state: sheet, send: sendSheet } = modal;
  const sheetStatus = sheet.open ? sheet.status : null;
  const liveModalCard = modal.item
    ? pendingCards.find((record) => record.view.id === modal.item!.id && record.view.createdAt === modal.item!.createdAt)
    : undefined;
  const activeModalCard = sheetStatus === "submitting"
    ? modal.item?.record
    : sheetStatus === "ready"
      ? liveModalCard ?? modal.item?.record
      : undefined;
  const inlineCards = visibleCards.filter(record => !isModalRequest(record));
  const modalKey = String(sheet.token);
  const [minimizedRequestId, setMinimizedRequestId] = useState<string | null>(null);
  const modalMinimized = Boolean(activeModalCard && onAnswer && (inTerminal || minimizedRequestId === modalKey));
  const locked = useSheetLock(sheet, paneVisible && !modalMinimized && waitingSynced && !!liveModalCard);
  // A hidden pane or the terminal view must not take the focus, Esc or the Android back press.
  const uncertainVisible = sheetStatus === "uncertain" && paneVisible && !inTerminal;
  const dismissUncertain = useCallback(() => {
    sendSheet({ type: "dismiss" });
    window.requestAnimationFrame(() => {
      composerInput.current?.focus({ preventScroll: true });
    });
  }, [sendSheet]);
  useEffect(() => {
    if (!uncertainVisible) return;
    return addBackStep(() => { dismissUncertain(); return true; });
  }, [uncertainVisible, dismissUncertain]);
  const [scrollPillVisible, setScrollPillVisible] = useState(false);
  const pendingRequests = requests.filter((record) => cardState(record, now) === "pending");
  // on a phone the Git workspace card would cover a new request, so it gives way
  const seenRequests = useRef(new Set<string>());
  const pendingRequestIdsKey = pendingRequests.map((record) => record.view.id).join("\n");
  useEffect(() => {
    if (!pendingRequestIdsKey) return;
    const ids = pendingRequestIdsKey.split("\n");
    const fresh = ids.some((id) => !seenRequests.current.has(id));
    for (const id of ids) seenRequests.current.add(id);
    if (fresh && phone) setWorkspaceOpen(false);
  }, [pendingRequestIdsKey, phone]);
  const shown = askedSession(session, pendingRequests.length);
  const managedClaude = session.engine === "claude" && session.liveIn === "nexbot" && !!session.terminal;
  const steerQuestionId = managedClaude && (session.state === "running" || session.state === "waiting")
    ? cliQuestionToSteer(pendingRequests.map((record) => record.view)) : undefined;
  const interruptWaiting = managedClaude && session.state === "waiting" && pendingRequests.length === 0;
  const waitingSteer = { questionId: steerQuestionId, ...(interruptWaiting ? { interruptWaiting: true } : {}) };
  // Keep a changed key until the pane switches to it, including if delivery fails.
  const replacementKey = useRef<CliSessionKey | null>(null);
  useEffect(() => {
    if (replacementKey.current === session.key) replacementKey.current = null;
  }, [session.key]);
  const { queue, refreshQueue, syncQueue } = useCliQueue(stream, session.key, false);
  const canCompact = !review && !isLaunchKey(session.key) && canCompactSession(session, features);
  const compactEntry = queue?.entries.find(entry => entry.command === "compact" &&
    (entry.status === "pending" || entry.status === "claimed" || entry.status === "failed" || entry.status === "uncertain"));
  const compactLock = useRef(false);
  const [compactBusy, setCompactBusy] = useState(false);
  const compactOutstanding = compactBusy || !!compactEntry;
  const compactBlocksMessages = compactBusy || (!!compactEntry && compactEntry.status !== "failed");
  const compactClaimed = compactEntry?.status === "claimed";
  const compactPaused = (compactEntry?.status === "uncertain" && queue?.pauseReason === "uncertain") ||
    (compactEntry?.status === "failed" && queue?.pauseReason === "failed" && !queue.entries.some(isVisibleQueueEntry));
  const [optimisticQueue, setOptimisticQueue] = useState<Array<{ tempId: string; messageId?: string; text: string; pasteRanges?: CliPasteRange[]; createdAt: number; previousIds: ReadonlySet<string> }>>([]);
  const effectiveQueue = useMemo<CliQueue | null>(() => {
    if (!optimisticQueue.length) return queue;
    const realEntries = queue?.entries ?? [];
    const realIds = new Set(realEntries.flatMap(entry => [entry.id, entry.clientMessageId]));
    // Older Core snapshots have only the outbox ID, which arrives separately in the HTTP receipt.
    const legacy = realEntries.filter(entry => !entry.clientMessageId && !optimisticQueue.some(local => local.messageId === entry.id));
    const pendingExtras: CliQueueEntry[] = optimisticQueue
      .filter(local => {
        if (realIds.has(local.tempId) || (local.messageId && realIds.has(local.messageId))) return false;
        const index = session.engine !== "codex" && !local.messageId ? legacy.findIndex(entry => !local.previousIds.has(entry.id) && entry.text === local.text) : -1;
        if (index < 0) return true;
        legacy.splice(index, 1);
        return false;
      })
      .map((entry, idx) => ({
        id: entry.messageId ?? entry.tempId,
        clientMessageId: entry.tempId,
        delivery: "queue",
        seq: (realEntries.at(-1)?.seq ?? 0) + idx + 1,
        text: entry.text,
        pasteRanges: entry.pasteRanges,
        status: "pending",
        version: 0,
        createdAt: entry.createdAt,
        updatedAt: entry.createdAt,
      }));
    if (!pendingExtras.length) return queue;
    return queue
      ? { ...queue, entries: [...realEntries, ...pendingExtras] }
      : { workbenchId: "", sessionKey: session.key, paused: false, entries: pendingExtras };
  }, [queue, optimisticQueue, session.key, session.engine]);
  useEffect(() => {
    if (!optimisticQueue.length || !queue?.entries.length) return;
    const realIds = new Set(queue.entries.flatMap(entry => [entry.id, entry.clientMessageId]));
    setOptimisticQueue((current) => {
      const next = current.filter(entry => !realIds.has(entry.tempId) && !(entry.messageId && realIds.has(entry.messageId)));
      return next.length === current.length ? current : next;
    });
  }, [queue, optimisticQueue.length]);
  const [guides, setGuides] = useState<GuideMessage[]>([]);
  useEffect(() => {
    if (!queue || !guides.length) return;
    setGuides((current) => {
      const next = current.filter((row) => {
        const entry = queue.entries.find(item => item.id === row.id);
        return !entry || (entry.status !== "uncertain" && entry.status !== "withdrawn");
      });
      return next.length === current.length ? current : next;
    });
  }, [queue, guides.length]);
  const receiveItems = useCallback((next: CliItem[]) => {
    itemsRef.current = next;
    observeTurnItems(next);
    if (workspaceOpenRef.current) bumpInfoItems(v => v + 1);
    setGuides(current => (current.length ? trackGuideStream(current, next) : current));
    setEchoes(list => (list.length ? settlePending(list, next) : list));
    setAwaiting(current => (current && hasNewAgentItem(next, current.known, engineRef.current) ? null : current));
    const nextRunning = isTailTurnRunning(next);
    setTailTurnRunning(prev => (prev === nextRunning ? prev : nextRunning));
  }, [observeTurnItems]);
  const [queueError, setQueueError] = useState("");
  async function changeCompact(action: "request" | "retry" | "withdraw", instructions?: string) {
    if (compactLock.current || (action !== "withdraw" && !canCompact)) return false;
    if (action === "request" ? compactEntry : !compactEntry || compactClaimed) return false;
    compactLock.current = true;
    setCompactBusy(true);
    setQueueError("");
    try {
      if (action === "withdraw" && compactEntry) {
        await withdrawQueued(compactEntry.id, compactEntry.version);
        await refreshQueue();
      } else {
        const options = action === "retry" && compactEntry
          ? { retryEntryId: compactEntry.id, expectedVersion: compactEntry.version } : { instructions };
        await syncQueue(() => compactSession(session.key, options));
      }
      return true;
    } catch (cause) {
      setQueueError(cliErrorText(cause));
      await refreshQueue();
      return false;
    } finally {
      compactLock.current = false;
      setCompactBusy(false);
    }
  }
  async function guideEntry(id: string, version: number) {
    setQueueError("");
    const entry = queue?.entries.find(row => row.id === id);
    if (!entry) return;
    const at = Date.now();
    const currentItems = itemsRef.current;
    const guide = { id, text: entry.text, pasteRanges: entry.pasteRanges, at, known: new Set(currentItems.map(item => item.id)),
      tail: guideTail(currentItems, id, at, guides) };
    // A Codex answer and a guide can have identical text. Keep the keyed
    // queue row until Core settles it and let the actual rollout supply the bubble.
    if (session.engine !== "codex") setGuides(previous => [...previous.filter(row => row.id !== id), guide]);
    try {
      const result = await steerQueued(id, version, waitingSteer);
      if (session.engine === "codex") {
        await refreshQueue();
        return;
      }
      // not taken into the turn (or delivery remained unconfirmed): keep/return it in the tray where the user can inspect or delete it
      if (result.entry.status === "pending" || result.entry.status === "failed" || result.entry.status === "uncertain") {
        setGuides(list => list.filter(row => row.id !== id));
        await refreshQueue();
        return;
      }
      setGuides(list => list.map(row => row.id === id ? { ...row,
        accepted: result.entry.status === "sent" || result.entry.status === "confirmed" } : row));
    } catch (error) {
      // A lost request can leave the original version pending. Never let the
      // optimistic guide hide its controls, even if refreshing also fails.
      setGuides(previous => previous.filter(row => row.id !== id));
      void refreshQueue();
      setQueueError(cliErrorText(error));
    }
  }
  const dismissMessage = useRef<(() => boolean) | null>(null);
  useEffect(() => {
    if (!back) return;
    back.current = () => {
      if (teamOpen) { setTeamOpen(false); return true; }
      if (workspaceOpen) { setWorkspaceOpen(false); return true; }
      return !inTerminal && (dismissMessage.current?.() ?? false);
    };
    return () => { back.current = null; };
  }, [back, teamOpen, workspaceOpen, inTerminal]);
  const [launch, setLaunch] = useState<LaunchChoice>(() => getLaunch(session.key));
  /** what the running CLI was started with or last told, so a send only switches when the choice changed.
   * Unknown (a session from before this was kept): the saved choice, which it was started with. */
  const [applied, setApplied] = useState<LaunchChoice>(() => getApplied(session.key) ?? launch);
  const markApplied = (key: string, value: LaunchChoice) => { setApplied(value); saveApplied(key, value); };
  const launchChanged = launch.model !== applied.model || launch.effort !== applied.effort;
  const [pendingSettings, setPendingSettings] = useState<{ id: string; key: string; choice: LaunchChoice }>();
  useEffect(() => {
    if (!pendingSettings || session.key !== pendingSettings.key) return;
    const status = queue?.entries.find(entry => entry.id === pendingSettings.id)?.status;
    if (status !== "sent" && status !== "confirmed") return;
    markApplied(session.key, pendingSettings.choice);
    setPendingSettings(undefined);
  }, [pendingSettings, queue, session.key]);
  // The permission mode picked in the + menu. A stopped session and an idle Antigravity session take it with the next
  // message; a CLI running in a terminal has no way in, so it takes it the next time it starts.
  const [permission, setPermission] = useState<PermissionChoice | null>(() => getPermission(session.key));
  useEffect(() => {
    setPermission(getPermission(session.key));
  }, [session.key]);
  useEffect(() => {
    if (!session.permissions || !permission?.pending || permission.mode !== session.permissions) return;
    const synced: PermissionChoice = { mode: session.permissions, pending: false };
    setPermission(synced);
    savePermission(session.key, synced);
  }, [session.key, session.permissions, permission?.pending, permission?.mode]);
  const permissionModes = review || compact ? [] : cliPermissionModes(session.engine, features ?? []);
  const managedProtocol = session.sendVia === "rpc" || session.sendVia === "acp" || (session.sendVia === "host" && session.liveIn === "background");
  const takeoverProtocol = (session.engine === "agy" && session.sendVia !== "acp") || ((session.engine === "pi" || session.engine === "zcode") && !session.sendVia);
  const takesNow = session.state === "stopped" || managedProtocol || takeoverProtocol;
  const effectivePermission = permission?.pending ? permission.mode : (session.permissions ?? permission?.mode);
  const choosePermission = (mode: CliPermissionMode) => {
    const matchesActive = session.permissions !== undefined
      ? session.permissions === mode
      : (!permission?.pending && permission?.mode === mode);
    const next: PermissionChoice = { mode, pending: !matchesActive };
    setPermission(next);
    savePermission(session.key, next);
  };
  const tookPermission = (key: CliSessionKey, mode: CliPermissionMode) => { const next = { mode, pending: false }; setPermission(next); savePermission(key, next); };
  async function prepareTerminal() {
    const pendingMode = !review && permission?.pending ? permission.mode : undefined;
    const options = !review && features?.includes("launchOptions")
      ? { ...(launch.model ? { model: launch.model } : {}), ...(launch.effort ? { effort: launch.effort } : {}) }
      : {};
    const launchOptions: CliLaunchOptions | undefined = (pendingMode || Object.keys(options).length)
      ? { ...options, ...(pendingMode ? { permissions: pendingMode } : {}) }
      : undefined;
    const res = await onTerminalOpen?.(launchOptions);
    if (!res) return;
    if (pendingMode && res.permissions === pendingMode) tookPermission(res.key, pendingMode);
    else if (pendingMode && res.key !== session.key) savePermission(res.key, { mode: pendingMode, pending: true });
    if (Object.keys(options).length && res.key !== session.key) saveLaunch(res.key, launch);
    if (Object.keys(options).length && res.applied === true) markApplied(res.key, launch);
    return res.key;
  }
  const chooseLaunch = (next: LaunchChoice) => {
    // a change not sent yet stays a change after the page reopens
    if (session.effort && session.effort !== applied.effort) markApplied(session.key, { ...applied, effort: session.effort });
    else if (!getApplied(session.key)) saveApplied(session.key, applied);
    setLaunch(next); saveLaunch(session.key, next);
  };
  // From a send until the session answers: a resumed CLI can take a while to
  // print anything, and without this the page looks like nothing happened.
  const [awaiting, setAwaiting] = useState<{ known: ReadonlySet<string>; resuming: boolean } | null>(() => echo && !startFailure ? { known: new Set(), resuming: false } : null);
  const awaitingActive = Boolean(
    awaiting &&
    !startFailure &&
    shown.state !== "waiting" &&
    (shown.state !== "stopped" || awaiting.resuming) &&
    shown.online &&
    !hasNewAgentItem(itemsRef.current, awaiting.known, session.engine),
  );
  useEffect(() => {
    if (awaiting && !awaitingActive) setAwaiting(null);
    else if (awaiting?.resuming && shown.state !== "stopped") setAwaiting({ ...awaiting, resuming: false });
  }, [awaiting, awaitingActive, shown.state]);
  const [scrollPinNonce, setScrollPinNonce] = useState(0);
  // Messages sent from this page show at once, before the session's records hold them.
  const [echoes, setEchoes] = useState<PendingSend[]>([]);
  const queuedIds = useMemo(() => new Set(queue?.entries.filter(isVisibleQueueEntry).flatMap(entry => [entry.id, entry.clientMessageId])), [queue]);
  const belongsToOutbox = useCallback((entry: PendingSend) => queuedIds.has(entry.queueId ?? entry.id), [queuedIds]);
  const visibleEchoes = useMemo(() => (echoes.length ? echoes.filter(entry => !belongsToOutbox(entry)) : echoes), [echoes, belongsToOutbox]);
  useEffect(() => {
    if (visibleEchoes.length < echoes.length) setEchoes(list => list.filter(entry => !belongsToOutbox(entry)));
  }, [belongsToOutbox, visibleEchoes.length, echoes.length]);
  // Messages this page sent directly keep their own bubble, even after the record has replaced it.
  const directSends = useRef(new Set<string>());
  const dropPending = (id: string) => {
    directSends.current.delete(id);
    setEchoes((list) => list.filter((entry) => entry.id !== id));
  };
  const showUploadPreview = useCallback((preview: AttachmentPreview | null) => {
    if (!preview) {
      uploadId.current = undefined;
      setUploadPreview(null);
      return;
    }
    const id = crypto.randomUUID();
    uploadId.current = id;
    setUploadPreview({ id, ...preview });
    setScrollPinNonce(n => n + 1);
  }, []);
  const projectedRunning = shown.state === "idle" && tailTurnRunning;
  // Core starts queued and retried messages on its own. Until it reports a result, that is output as well.
  const outgoing = queue?.entries.find(entry => isOutgoingQueueEntry(entry) && entry.delivery !== "steer");
  const outgoingId = outgoing?.id;
  const outgoingWait = useRef<{ id: string; known: ReadonlySet<string>; command: boolean } | null>(null);
  useEffect(() => {
    const held = outgoingWait.current;
    if (held && held.id !== outgoingId) {
      outgoingWait.current = null;
      const status = queue?.entries.find(entry => entry.id === held.id)?.status;
      // A slash command may never answer, and only a managed session reports that its turn began.
      if ((!status || status === "sent" || status === "confirmed") && !held.command && (managedTerminal || managedProtocol)) {
        setAwaiting(current => current ?? { known: held.known, resuming: false });
      }
    }
    if (outgoing && !outgoingWait.current) {
      outgoingWait.current = { id: outgoing.id, known: new Set(itemsRef.current.map(item => item.id)), command: outgoing.text.trimStart().startsWith("/") };
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [outgoingId]);
  // Resuming, applying settings and waiting for the first word are all output to the person who sent it.
  const handingOver = !!outgoingId && shown.online && shown.state !== "waiting";
  const outputting = !startFailure && (handingOver || (shown.online && (shown.state === "running" || projectedRunning)) || (!uploadPreview && awaitingActive));
  const waitingSince = awaitingActive ? awaiting?.known : undefined;
  const working = useMemo(() => outputting ? { label: "输出中", waitingSince, handingOver } : undefined, [outputting, waitingSince, handingOver]);
  const guidedSet = useMemo(() => new Set(guides.map((guide) => guide.id)), [guides]);
  const pendingForTranscript = useMemo(
    () => [
      ...visibleEchoes.filter((row) => !row.queueId || !guidedSet.has(row.queueId)),
      ...(uploadPreview ? [uploadPreview] : []),
    ],
    [visibleEchoes, guidedSet, uploadPreview],
  );

  async function send(text:string, delivery?:"send"|"queue"|"steer", retry?: SendRetry, pasteRanges = retry?.options.pasteRanges) {
    dismissLapsed();
    setStreamSuggestion(null);
    const known = new Set(itemsRef.current.map((item) => item.id));
    const localId = uploadId.current;
    const echoId = retry?.options.clientMessageId ?? localId ?? crypto.randomUUID();
    if (localId) showUploadPreview(null);
    const canQueue = !review && composerMode(shown).kind === "send" && (managedTerminal || managedProtocol || (shown.engine === "claude" && shown.sendVia === "inbox"));
    const hasPendingQueue = Boolean(handingOver || effectiveQueue?.entries.some(isVisibleQueueEntry) || (effectiveQueue?.paused && !compactPaused && compactEntry));
    const shouldQueue = delivery === "queue" || (!delivery && canQueue && Boolean(shown.state === "running" || shown.state === "waiting" || projectedRunning || awaitingActive || compactBlocksMessages || hasPendingQueue));
    if (shouldQueue) {
      // The stream and HTTP receipt may arrive in either order; place directly in the tray without flashing in the transcript.
      const tempId = echoId;
      const previousIds = new Set(queue?.entries.map(entry => entry.id));
      setOptimisticQueue(list => [...list, { tempId, text, pasteRanges, createdAt: Date.now(), previousIds }]);
      try { return await deliver(text, known, "queue", echoId, retry, pasteRanges, tempId); }
      catch (cause) {
        setOptimisticQueue((list) => list.filter((entry) => entry.tempId !== tempId));
        throw cause;
      }
    }
    if (!localId) setScrollPinNonce(n => n + 1);
    noteTurnSend();
    // the message and the dots show before any request leaves
    directSends.current.add(echoId);
    setEchoes((list) => [...list, { id: echoId, text, pasteRanges, at: Date.now(), known }]);
    setAwaiting({ known, resuming: session.state === "stopped" && !replacementKey.current });
    try { return await deliver(text, known, delivery, echoId, retry, pasteRanges); }
    catch (cause) { dropPending(echoId); setAwaiting(current => current?.known === known ? null : current); throw cause; }
  }

  async function deliver(text:string, known:ReadonlySet<string>, delivery:"send"|"queue"|"steer"|undefined, echoId:string, retry?:SendRetry, pasteRanges?: CliPasteRange[], optimisticQueueId?:string) {
    // Let the device report the actual failure. A workbench send could instead
    // park this message in the outbox when the device or channel is unavailable.
    const direct = !review && session.state !== "stopped" && composerMode(shown).kind === "blocked";
    const options = { ...(launch.model ? { model: launch.model } : {}), ...(launch.effort ? { effort: launch.effort } : {}) };
    const pendingMode = !review && permission?.pending ? permission.mode : undefined;
    let key = replacementKey.current ?? session.key;
    if (!retry && session.state === "stopped" && !replacementKey.current) {
      // the chosen model, effort and permission mode start the CLI (an older executor only takes a plain continue)
      const launchOptions = { ...(!review && features?.includes("launchOptions") ? options : {}), ...(pendingMode ? { permissions: pendingMode } : {}) };
      const continued = await continueSession(session.key, Object.keys(launchOptions).length ? launchOptions : undefined);
      key = continued.key;
      if (key !== session.key) replacementKey.current = key;
      if (!continued.pendingHandoff) {
        markApplied(key, launch);
        if (pendingMode) tookPermission(key, pendingMode);
      }
    }
    if (!retry && ((!direct && managedProtocol) || takeoverProtocol) && !review && session.state === "idle" && delivery !== "steer" && delivery !== "queue" && (launchChanged || (pendingMode && key === session.key))) {
      const next = { ...options, ...(pendingMode ? { permissions: pendingMode } : {}) };
      let continued: Awaited<ReturnType<typeof continueSession>> | undefined;
      if (Object.keys(next).length) {
        continued = await continueSession(key, next);
        if (continued?.key) {
          key = continued.key;
          if (key !== session.key) replacementKey.current = key;
        }
      }
      if (!continued?.pendingHandoff) {
        markApplied(key, launch);
        if (pendingMode) tookPermission(key, pendingMode);
      }
    }
    let claudeSettings = retry?.options.claudeSettings;
    // When a handoff is still pending, update via /continue instead so config commands never consume the first handoff message.
    if (!retry && !direct && delivery !== "steer" && !review && managedClaude && session.state !== "stopped" && !isHiddenQueueCommand(text) && launchChanged) {
      if (hasPendingHandoff) {
        const next: CliLaunchOptions = { ...options, ...(pendingMode ? { permissions: pendingMode } : {}) };
        if (Object.keys(next).length) {
          const updated = await continueSession(key, next);
          if (!updated.pendingHandoff) {
            markApplied(key, launch);
            if (pendingMode) tookPermission(key, pendingMode);
          }
        }
      } else {
        const change: ClaudeSessionSettings = {};
        if (launch.model !== applied.model) change.model = launch.model || "default";
        if (launch.effort && (change.model || launch.effort !== applied.effort)) change.effort = launch.effort;
        if (change.model || change.effort) {
          if (!features?.includes("claudeSettings")) throw new CliApiError(CLI_OUTDATED_TEXT);
          claudeSettings = change;
        }
      }
    }
    let result: unknown;
    if(review&&details?.quote&&!details.quoteSent){
      result=await review.run("quoted-send",key,{text});
    } else {
      result=await sendMessage(retry?.key ?? key, text, retry?.options ?? (direct ? (pasteRanges ? { pasteRanges } : undefined) : {
        pasteRanges,
        delivery: delivery ?? "send",
        clientMessageId: echoId,
        requestId: crypto.randomUUID(),
        ...(claudeSettings ? { claudeSettings } : {}),
        ...(delivery === "steer" ? waitingSteer : {}),
      }));
      // Keep the local queue bubble until the outbox stream takes over.
      const outcome = result as Awaited<ReturnType<typeof sendMessage>>;
      if (claudeSettings) {
        const choice = {
          model: claudeSettings.model === "default" ? "" : claudeSettings.model ?? applied.model,
          effort: claudeSettings.effort ?? (claudeSettings.model ? "" : applied.effort),
        };
        if (outcome.status === "sent" || outcome.status === "confirmed") {
          markApplied(key, choice);
          setPendingSettings(undefined);
        } else {
          // A queued or partially failed switch makes the previous selection uncertain too.
          markApplied(key, { model: claudeSettings.model ? "" : applied.model, effort: "" });
          if (outcome.messageId) setPendingSettings({ id: outcome.messageId, key, choice });
        }
      }
      if (outcome.status === "withdrawn") {
        // A late receipt for a withdrawn entry must not recreate a local echo.
        dropPending(echoId);
        setOptimisticQueue(list => list.filter(entry => entry.tempId !== optimisticQueueId));
        setAwaiting(current => current?.known === known ? null : current);
        void refreshQueue();
      } else if (outcome.queued) {
        const messageId = (result as { messageId?: string }).messageId;
        if (optimisticQueueId) {
          if (messageId) setOptimisticQueue((list) => list.map((entry) => entry.tempId === optimisticQueueId ? { ...entry, messageId } : entry));
        } else {
          dropPending(echoId);
          if (messageId) {
            const previousIds = new Set(queue?.entries.map(entry => entry.id));
            setOptimisticQueue((list) => list.some((entry) => entry.tempId === echoId || entry.messageId === messageId)
              ? list
              : [...list, { tempId: echoId, messageId, text, pasteRanges, createdAt: Date.now(), previousIds }]);
          }
        }
        const refreshed = refreshQueue();
        if (optimisticQueueId && !messageId) {
          void refreshed.finally(() => {
            setOptimisticQueue((list) => list.filter((entry) => entry.tempId !== optimisticQueueId));
          });
        } else if (outcome.status === "failed") {
          await refreshed;
        }
        if (!optimisticQueueId) setAwaiting(current => current?.known === known ? null : current);
      } else if (optimisticQueueId) {
        // Only a send originally expected to queue needs to start waiting here.
        // A late direct-send receipt must not restart an already finished wait.
        setOptimisticQueue(list => list.filter(entry => entry.tempId !== optimisticQueueId));
        setEchoes(list => settlePending([...list, { id: echoId, text, pasteRanges, at: Date.now(), known }], itemsRef.current));
        setAwaiting({ known, resuming: false });
      } else if (outcome.held) {
        setAwaiting(current => current?.known === known ? null : current);
      }
    }
    if(key!==session.key){transferGoal(session.key,key);onKeyChange(key)}
    return result;
  }

  /** Stopping pauses this session's queue in Core before the interrupt leaves. */
  async function stop() {
    const result = await stopSession(session.key, crypto.randomUUID());
    setAwaiting(current => current === awaiting ? null : current);
    return result;
  }
  const managedTerminal = shown.liveIn === "nexbot" && !!shown.terminal;
  // The inline editor owns in-flight revisions. Uncertain ones still need a withdrawal control.
  const chatEntries = useMemo(() => effectiveQueue?.entries.filter(entry =>
    !entry.revisesMessageId || entry.status === "pending" || entry.status === "failed" || entry.status === "uncertain"), [effectiveQueue]);
  const canRegenerate = !compact && !review && !compactBlocksMessages && !effectiveQueue?.paused && shown.online &&
    features?.includes("regenerate") && (managedTerminal || managedProtocol || shown.sendVia === "daemon" ||
      (shown.engine === "claude" && shown.sendVia === "inbox"));
  async function regenerate(messageId: string, text: string, requestId: string) {
    setStreamSuggestion(null);
    if (effectiveQueue?.entries.some(entry => entry.revisesMessageId === messageId &&
      ["pending", "claimed", "uncertain"].includes(entry.status))) throw new CliApiError("请等本轮结束后再试");
    const known = new Set(itemsRef.current.map(item => item.id));
    const result = await sendMessage(session.key, text, {
      delivery: "send", clientMessageId: requestId, requestId, revisesMessageId: messageId,
    });
    if ((result.status !== "sent" && result.status !== "confirmed") || result.held || (result.delivery === "unconfirmed" && !result.nativeQueued)) {
      void refreshQueue();
      if (result.status === "withdrawn") throw new CliApiError("本轮已结束", "turn_changed");
      throw new CliApiError(deliveryNote(result) || "发送失败");
    }
    noteTurnSend();
    setScrollPinNonce(n => n + 1);
    setAwaiting({ known, resuming: false });
  }
  const dismissSuggestion = useCallback(() => {
    setStreamSuggestion(null);
  }, []);
  const composerSuggestion = useMemo(
    () =>
      streamSuggestion?.key === session.key &&
      !inTerminal &&
      shown.online &&
      shown.state !== "running" &&
      !projectedRunning &&
      !awaitingActive &&
      !compactBlocksMessages &&
      !startFailure &&
      pendingRequests.length === 0 &&
      !activeModalCard
        ? { text: streamSuggestion.text, id: streamSuggestion.id, turnId: streamSuggestion.turnId }
        : undefined,
    [
      streamSuggestion,
      session.key,
      inTerminal,
      shown.online,
      shown.state,
      projectedRunning,
      awaitingActive,
      compactBlocksMessages,
      startFailure,
      pendingRequests.length,
      activeModalCard,
    ],
  );

  const canSteer = shown.online && !compactBlocksMessages && !effectiveQueue?.paused && (
    (managedTerminal && (steerQuestionId || interruptWaiting)) ||
    (shown.state === "running" && (managedTerminal || managedProtocol || (shown.engine === "claude" && shown.sendVia === "inbox" && features?.includes("inboxSteer"))))
  );
  const steerLabel = !canSteer ? undefined : steerQuestionId ? "取消提问并引导" : interruptWaiting ? "中断并引导" : "引导";
  const fixtureEntries = useMemo(() => details?.queue?.map((row, index): CliQueueEntry => ({
    ...row, seq: index + 1, status: "pending", version: 1, createdAt: 0, updatedAt: 0,
  })), [details?.queue]);
  const allQueueEntries = review ? fixtureEntries : chatEntries;
  const transcriptEntries = useMemo(() => allQueueEntries?.filter(entry =>
    entry.status !== "claimed" || !directSends.current.has(entry.clientMessageId ?? entry.id)), [allQueueEntries]);
  const trayEntries = useMemo(
    () => (allQueueEntries ?? []).filter(entry => isVisibleQueueEntry(entry) && !guidedSet.has(entry.id)),
    [allQueueEntries, guidedSet],
  );
  const queuePausedNotice = Boolean(
    !review && effectiveQueue?.paused && !compactPaused && (
      effectiveQueue.pauseReason === "uncertain"
        ? (compactEntry?.status === "pending" || trayEntries.some(entry => entry.status === "pending"))
        : (compactEntry || trayEntries.length > 0)
    ),
  );
  const hasQueueTray = trayEntries.length > 0 || queuePausedNotice || Boolean(queueError);
  async function openQueuedInSide(entry: CliQueueEntry) {
    if (!onSideOpen) return;
    if (review) {
      await review.run("unqueue", session.key, { id: entry.id });
    } else {
      await withdrawQueued(entry.id, entry.version);
      await refreshQueue();
    }
    await onSideOpen("", entry.text);
  }
  async function retryQueued(id: string, version: number, text: string, errorCode?: string) {
    setQueueError("");
    let targetKey = replacementKey.current ?? session.key;
    try {
      if (shown.state === "stopped" || errorCode === "stopped") {
        const continued = await continueSession(targetKey);
        targetKey = continued.key;
        if (targetKey !== session.key) {
          replacementKey.current = targetKey;
          transferGoal(session.key, targetKey);
          onKeyChange(targetKey);
        }
      }
      await editQueued(id, version, text);
      await resumeQueue(targetKey);
    } finally {
      await refreshQueue();
    }
  }
  async function resume() {
    setQueueError("");
    const failedOnly = effectiveQueue?.pauseReason === "failed"
      && !trayEntries.some((entry) => entry.status === "pending");
    const headFailed = failedOnly ? trayEntries.find((entry) => entry.status === "failed" && entry.version > 0) : undefined;
    if (headFailed) {
      try { await retryQueued(headFailed.id, headFailed.version, headFailed.text, headFailed.errorCode); }
      catch (cause) { setQueueError(cliErrorText(cause)); }
      return;
    }
    let targetKey = replacementKey.current ?? session.key;
    try {
      if (shown.state === "stopped") {
        const continued = await continueSession(targetKey);
        targetKey = continued.key;
        if (targetKey !== session.key) {
          replacementKey.current = targetKey;
          transferGoal(session.key, targetKey);
          onKeyChange(targetKey);
        }
      }
      await resumeQueue(targetKey);
      await refreshQueue();
    } catch (cause) {
      setQueueError(cliErrorText(cause));
    }
  }
  const activeTeamRun = teamRuns?.find((run) => isRunLive(run.status));
  const visibleActiveWorkers = activeTeamRun ? visibleTeamWorkers(activeTeamRun.workers) : [];
  const hasVisibleHistoryRuns = Boolean(teamRuns?.some((run) => run.id !== activeTeamRun?.id && visibleTeamWorkers(run.workers).length > 0));
  const showTeamControl = !compact && Boolean(activeTeamRun || hasVisibleHistoryRuns);
  const teamDotTone = !activeTeamRun ? null
    : activeTeamRun.limitHit || activeTeamRun.heldCount || visibleActiveWorkers.some((worker) => worker.status === "waiting") ? "alert"
      : activeTeamRun.status === "paused" ? "paused"
        : visibleActiveWorkers.some((worker) => isWorkerWorking(worker.status)) ? "running"
          : null;
  const workerStatusTone = !workerBinding ? null
    : pendingRequests.length > 0 || shown.state === "waiting" || workerBinding.worker.status === "waiting" ? "waiting"
      : shown.online && (shown.state === "running" || workerBinding.worker.status === "starting") ? "running"
        : workerBinding.worker.status === "failed" ? "failed"
          : workerBinding.worker.status === "reported" ? "reported"
            : "stopped";

  const workerStatus = workerStatusTone && workerBinding && (
    <span className="na-team-status" data-tone={workerStatusTone}>
      {workerStatusTone === "waiting" ? "等你处理" : workerStatusTone === "running" ? "工作中" : TEAM_WORKER_STATUS_LABEL[workerBinding.worker.status]}
    </span>
  );
  const workerMeta = workerBinding && <span className="na-worker-banner-meta">
    {workerBinding.worker.role ? <><span>{workerBinding.worker.role}</span><span className="na-team-meta-sep" aria-hidden="true">·</span></> : null}
    <span className={workerBinding.worker.permissions === "readonly" ? "na-team-perm-readonly" : undefined}>
      {cliPermissionLabel(workerBinding.worker.engine, workerBinding.worker.permissions)}
    </span>
    <span className="na-team-meta-sep" aria-hidden="true">·</span>
    <code>{workerBinding.worker.name}</code>
    {!phone && workerStatus && <><span className="na-team-meta-sep" aria-hidden="true">·</span>{workerStatus}</>}
  </span>;

  const stopRef = useRef(stop);
  stopRef.current = stop;
  const handleStop = useCallback(
    () => (review ? interruptSession(session.key) : stopRef.current()),
    [review, session.key],
  );
  const regenerateRef = useRef(regenerate);
  regenerateRef.current = regenerate;
  const handleRegenerate = useCallback(
    (messageId: string, text: string, requestId: string) => regenerateRef.current(messageId, text, requestId),
    [],
  );

  const companionsActive = paneVisible && !inTerminal && !scrollPillVisible && !modalMinimized;

  const chat = (
    <>
      <div className="cli-pane-main">
        <div className={"cli-pane-body"+(compact?"":" na-conversation-body")}>
          <TranscriptView hidden={inTerminal} paneVisible={paneVisible} notificationNonce={notificationNonce} compact={compact} active={session.state === "running" || session.state === "waiting"} running={session.state === "running"} echo={echo} onEchoSettled={onEchoSettled} guides={guides} queueEntries={transcriptEntries} teamRuns={!compact ? teamRuns : undefined}
            pending={pendingForTranscript} working={compactClaimed ? undefined : working} scrollPinNonce={scrollPinNonce} onItems={receiveItems} onSide={handleSideOpen} onBranch={handleBranchReply} branching={branching} regenerate={canRegenerate ? handleRegenerate : undefined} dismissMessage={dismissMessage} onSelectSession={onSelectSession} engine={session.engine} stream={stream} sessionKey={session.key} notes={notes} onNotes={changeTranscriptNotes}
            onStop={session.state === "running" ? handleStop : undefined} onScrollPillChange={setScrollPillVisible} />
        </div>
        {startFailure ? (
          <div className="cli-requests" role="region" aria-label="会话没有启动">
            <div className="cli-msg is-assistant na-launch-reply">
              <div className="na-byline"><HarnessMark agentId={session.engine}/><b>{AGENT_LABEL[session.engine]}</b></div>
              <div className="cli-notice na-launch-error" data-level="error" role="alert">
                <span>{userErrorText(startFailure.error, "无法启动会话")}</span>
                <ConversationActionButton onClick={startFailure.onRetry}><RotateCcw size={13} aria-hidden="true"/>重试</ConversationActionButton>
                <ConversationActionButton tone="dark" onClick={startFailure.onDismiss}><X size={13} aria-hidden="true"/>关闭</ConversationActionButton>
              </div>
            </div>
          </div>
        ) : null}
        {inlineCards.length && onAnswer ? (
          <div className="cli-requests" role="region" aria-label="等你处理的请求">
            {inlineCards.map((record) => (
              <RequestCard
                key={record.view.id}
                record={record}
                keepDraft={!!onFloatSent}
                now={now}
                onAnswer={onAnswer}
                queueCount={cardState(record, now) === "pending" ? pendingCards.length : 1}
                onRetry={() => void send("刚才的请求过期了，我没来得及处理。请重新发起。")}
                onDismiss={onDismissRequests ? () => onDismissRequests([record.view.id]) : undefined}
              />
            ))}
          </div>
        ) : null}
        {uncertainVisible ? (
          <SessionUncertainDialog message={uncertainText(sheet)} phone={phone} onDismiss={dismissUncertain} />
        ) : activeModalCard && onAnswer ? (
          <div className="cli-requests cli-request-modal-host" role="region" aria-label="等你处理的请求">
            <RequestCard
              key={modalKey}
              record={activeModalCard}
              now={now}
              onAnswer={async (id, decision, answers, always) => {
                const input = composerInput.current;
                const discuss = decision === "discuss";
                if (!sheet.open || locked || id !== activeModalCard.view.id || !modal.begin(sheet.token, discuss || decision === "skip")) return;
                const success = await submitSheetAnswer(
                  () => onAnswer(id, decision, answers, always),
                  result => modal.finish(sheet.token, result),
                );
                if (success && discuss && input === composerInput.current) {
                  const next = modal.current();
                  setMinimizedRequestId(next.open ? String(next.token) : null);
                  input?.focus({ preventScroll: true });
                }
              }}
              queueCount={pendingCards.length}
              minimized={modalMinimized}
              onMinimize={() => setMinimizedRequestId(modalKey)}
              onExpand={() => setMinimizedRequestId(null)}
              sheetContext={{
                locked,
                retryWaiting,
                paneVisible,
                who: heading,
                meta: formatAgentSessionMeta(session, device),
                remainingLabel: pendingCards.length > 1 ? `还有 ${pendingCards.length - 1} 件` : undefined,
              }}
            />
          </div>
        ) : null}
      </div>
      {compactEntry && <div className="na-compact-status" role="status" aria-busy={compactBusy}>
        <span title={compactEntry.errorMessage ? userErrorText(compactEntry.errorMessage, "压缩失败") : undefined}>{compactClaimed ? "正在压缩上下文…" : compactEntry.status === "pending" ? "本轮结束后压缩"
          : compactEntry.status === "failed" ? userErrorText(compactEntry.errorMessage, "压缩失败") : "压缩失败"}</span>
        {compactEntry.status === "failed" && <button type="button" disabled={compactBusy || !canCompact} onClick={() => void changeCompact("retry")}>重试</button>}
        {!compactClaimed && <button type="button" disabled={compactBusy} onClick={() => void changeCompact("withdraw")}>
          {compactEntry.status === "pending" ? "撤销" : compactEntry.status === "failed" ? "取消" : "关闭"}
        </button>}
      </div>}
      <div className="na-composer-dock">
        <QueueTray
          entries={trayEntries}
          engine={session.engine}
          steerLabel={steerLabel}
          paused={queuePausedNotice}
          pauseReason={effectiveQueue?.pauseReason}
          online={shown.online}
          error={queueError}
          onDismissError={() => setQueueError("")}
          onResume={resume}
          onSteer={review ? undefined : guideEntry}
          onRetry={review ? undefined : (id, version, text) => retryQueued(id, version, text, trayEntries.find((entry) => entry.id === id)?.errorCode)}
          onEdit={review ? undefined : async (id, version, text) => { try { await editQueued(id, version, text); } finally { await refreshQueue(); } }}
          onWithdraw={review ? id => review.run("unqueue", session.key, { id }) : async (id, version) => { try { await withdrawQueued(id, version); } finally { await refreshQueue(); } }}
          onOpenInSide={!compact && onSideOpen ? openQueuedInSide : undefined}
        />
        <Composer
          session={shown} inputRef={composerInput} notes={notes} onNotes={updateNotes}
          draftStream={reportDraft ? stream : undefined}
          onCompact={canCompact ? instructions => changeCompact("request", instructions) : undefined}
          compactOutstanding={compactOutstanding}
          queueBusy={compactBlocksMessages || awaitingActive || projectedRunning} handingOver={handingOver}
          features={features} launch={launch} appliedEffort={applied.effort} onLaunch={chooseLaunch}
          permissions={permissionModes.length ? { modes: permissionModes, value: effectivePermission, pending: permission?.pending ? (takesNow ? "发送下一条消息时生效" : "会话下次启动时生效") : undefined, onChange: choosePermission } : undefined}
          onSend={send} onFloatSent={onFloatSent} onUploadPreview={showUploadPreview}
          onInterrupt={() => review ? interruptSession(session.key) : stop()}
          steerQuestionId={steerQuestionId} interruptWaiting={interruptWaiting}
          telemetry={telemetry}
          hideCompanions={Boolean(hideCompanions || hasQueueTray || compactEntry)}
          companionsActive={companionsActive}
          autoFocus={!inTerminal && autoFocusComposer}
          celebrateNonce={celebrateNonce}
          onInspectPaste={onInspectPaste}
          accounts={device?.accounts}
          activeAccountId={activeAccountId}
          onSwitchAccount={onSwitchAccount}
          onManageAccounts={onManageAccounts}
          suggestion={composerSuggestion}
          onDismissSuggestion={dismissSuggestion}
        />
      </div>
    </>
  );

  return (
    <section className="cli-pane" aria-label={heading}>
      {!onFloatSent && <header className="cli-pane-head">
        <button type="button" className="icon-button cli-back" aria-label={backLabel} onClick={onBack}><ArrowLeft size={18} /></button>
        <div className="cli-pane-title">
          <strong title={heading}>{heading}</strong>

        </div>
        {status?<span className="cli-chip" data-tone={sessionTone(shown)}>{status}</span>
          :(!shown.online||shown.state==="running")?<span className="cli-chip" data-tone={sessionTone(shown)}>{sessionStatusLabel(shown)}</span>:null}
        {terminalAvailable && <SegmentedControl<SessionView> className="cli-view-switch" label={labels.sessionView} value={view}
          onChange={changeView} options={[
            { value: "chat", ariaLabel: labels.chat, title: labels.chat,
              label: <><MessageSquare size={16} aria-hidden="true"/><span>{labels.chat}</span></> },
            { value: "terminal", ariaLabel: labels.terminal, title: `${labels.terminal} ${shortcut}`,
              label: <><SquareTerminal size={16} aria-hidden="true"/><span>{labels.terminal}</span></> },
          ]}/>}
        {showTeamControl ? (
          <button
            type="button"
            ref={teamToggle}
            className="na-team-trigger"
            data-muted={activeTeamRun ? undefined : "1"}
            aria-controls={teamPanelId}
            aria-expanded={teamOpen}
            aria-label={activeTeamRun ? (visibleActiveWorkers.length > 0 ? `协作 ${visibleActiveWorkers.length}` : "协作") : "协作记录"}
            title={activeTeamRun ? "协作详情" : "历史协作"}
            onClick={() => { setWorkspaceOpen(false); setTeamOpen((open) => !open); }}
          >
            <Network size={14} aria-hidden="true" />
            <span>{activeTeamRun ? (visibleActiveWorkers.length > 0 ? `协作 ${visibleActiveWorkers.length}` : "协作") : "协作"}</span>
            {teamDotTone ? <i className="na-team-trigger-dot" data-tone={teamDotTone} aria-hidden="true" /> : null}
          </button>
        ) : null}
        {sideCount>0 && onSideOpen && !compact ? <button type="button" className="cli-open-local na-side-count" title="侧边会话" aria-label={"侧边会话 "+sideCount} onClick={()=>void onSideOpen()}><MessageSquare size={14}/>{sideCount}</button> : null}
        {onOpenFloat && <button type="button" className="na-workspace-toggle" title="在悬浮窗中打开" aria-label="在悬浮窗中打开" onClick={onOpenFloat}><PictureInPicture2 size={17}/></button>}
        {!compact && <button type="button" ref={workspaceToggle} className="na-workspace-toggle"
          aria-label="Git 工作区" aria-controls={workspaceId} aria-expanded={workspaceOpen}
          title={workspaceOpen?"收起 Git 工作区":"展开 Git 工作区"} onClick={()=>{setTeamOpen(false);setWorkspaceOpen(open=>!open)}}>
          <GitBranch size={17}/>
        </button>}
        {onSideRestore && <button type="button" className="na-side-restore" title="展开侧边栏" aria-label="展开侧边栏" aria-expanded={false} onClick={onSideRestore}>
          <PanelRightOpen size={17}/>
        </button>}
      </header>}
      {attention?.dispatch && <SessionDispatch key={attention.dispatch.id}
        view={attention} asked={pendingRequests.length} bots={bots} onOpenBot={onOpenBot} onCancelDispatch={onCancelDispatch}/>}
      {!compact && workerBinding ? (
        <div className="na-worker-banner" role="region" aria-label="协作信息">
          <button
            type="button"
            className="na-worker-back"
            title="返回主会话"
            disabled={!onSelectSession}
            onClick={() => onSelectSession?.(workerBinding.run.leadKey)}
          >
            {phone ? <>
              <CornerUpLeft size={16} aria-hidden="true" />
              <span className="na-assignment-copy">
                <strong>来自 {leadTitle || workerBinding.run.title}</strong>
                {workerMeta}
              </span>
              {workerStatus}
            </> : <>
              <Network size={13.5} aria-hidden="true" />
              <span>协作 · 来自</span>
              <strong title={leadTitle || workerBinding.run.title}>{leadTitle || workerBinding.run.title}</strong>
            </>}
          </button>
          {!phone && workerMeta}
        </div>
      ) : null}
      {branchError?<div role="alert" className="cli-banner">{branchError}<button type="button" className="text-button" onClick={()=>setBranchError("")}>关闭</button></div>:null}
      {compact && details?.quote?<blockquote className="na-side-quote" aria-label="引用的原文">{details.quote}</blockquote>:null}
      {compact ? chat : <div className="cli-view-stack">
        <div className="cli-chat-view" inert={inTerminal} aria-hidden={inTerminal}>{chat}</div>
        {terminal && mounted && <TerminalView key={session.key} sessionKey={session.key} stream={stream}
          connected={terminal.connected} dark={terminal.dark} hidden={!inTerminal || !terminal.visible}/>}
        {/* Header popovers stay accessible in both views. */}
        {showTeamControl && teamRuns ? (
          <div
            ref={teamLayer}
            id={teamPanelId}
            className="na-workspace-layer na-team-layer"
            data-open={teamOpen}
            inert={!teamOpen}
            aria-hidden={!teamOpen}
            onKeyDown={(event) => {
              if (event.key === "Escape" && !(event.target as Element).closest("dialog")) { setTeamOpen(false); teamToggle.current?.focus(); }
            }}
          >
            {teamOpen ? (
              <LiveTeamPanel
                leadKey={session.key}
                fallbackRuns={teamRuns}
                selectedKey={session.key}
                onOpenSession={(key) => { setTeamOpen(false); onSelectSession?.(key); }}
                onPause={onTeamPause ?? (async () => {})}
                onResume={onTeamResume ?? (async () => {})}
                onCancel={onTeamCancel ?? (async () => {})}
                onStopWorker={onTeamStopWorker ?? (async () => {})}
                onRetryWorker={onTeamRetryWorker}
                onHandoffDone={onTeamRefresh}
                onAnswer={onTeamAnswer}
                permissionDetail={permissionDetail}
                requestFor={requestFor}
                onOpenWaitingRequest={onOpenWaitingRequest ? (req, opener) => { setTeamOpen(false); onOpenWaitingRequest(req, opener); } : undefined}
                device={device}
              />
            ) : null}
          </div>
        ) : null}
        <div ref={workspaceLayer} id={workspaceId} className="na-workspace-layer" data-open={workspaceOpen} inert={!workspaceOpen} aria-hidden={!workspaceOpen}
          onKeyDown={event=>{if(event.key==="Escape" && !(event.target as Element).closest("dialog")){setWorkspaceOpen(false);workspaceToggle.current?.focus()}}}>
          <SessionInfoCard key={session.key} stream={stream} session={session} device={device} items={workspaceOpen ? itemsRef.current : NO_ITEMS} open={workspaceOpen && paneVisible && terminal?.visible !== false}
            onTerminalOpen={terminalAvailable ? () => changeView("terminal") : undefined}/>
        </div>
      </div>}
    </section>
  );
}

function SessionUncertainDialog({
  message,
  phone,
  onDismiss,
}: {
  message: string;
  phone: boolean;
  onDismiss(): void;
}) {
  const cardRef = useRef<HTMLElement>(null);
  useModalFocus(true, cardRef);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      event.preventDefault();
      onDismiss();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [onDismiss]);

  return (
    <div
      className="na-request-modal-overlay"
      onClick={(event) => {
        if (event.target === event.currentTarget) onDismiss();
      }}
    >
      {phone ? (
        <article
          ref={cardRef}
          tabIndex={-1}
          className="cli-request na-island is-modal na-ask is-mobile-sheet"
          data-state="pending"
          role="dialog"
          aria-modal="true"
          aria-label="等你处理"
        >
          <div className="na-sheet-body">
            <div className="na-sheet-status-box is-error" role="alert">{message}</div>
          </div>
          <div className="na-sheet-single">
            <button type="button" className="na-sheet-act is-yes" onClick={onDismiss}>知道了</button>
          </div>
        </article>
      ) : (
        <article
          ref={cardRef}
          tabIndex={-1}
          className="cli-request na-island is-modal na-ask"
          data-state="pending"
          role="dialog"
          aria-modal="true"
          aria-label="等你处理"
        >
          <div className="na-request-modal-body">
            <p className="na-request-modal-message" role="alert">{message}</p>
          </div>
          <div className="na-request-modal-foot">
            <span />
            <div className="cli-request-actions na-island-pill">
              <ConversationActionButton onClick={onDismiss}>知道了</ConversationActionButton>
            </div>
          </div>
        </article>
      )}
    </div>
  );
}

export const SessionPane = memo(SessionPaneImpl);
