// Mobile-only on-demand data controller for the "等你处理" floating tray,
// shared action sheet, and Android notification interception.
// Keeps AgentDesktop thin and never mounts CliAgentsWorkspace on the Bot tab.
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type {
  CliDeviceView,
  CliRequestView,
  CliSessionKey,
  CliSessionView,
} from "../../../shared/cli-agents";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import { BOARD_MAX_WAITING, type CliBoardWaitingItem } from "../../../shared/cli-board";
import type { Job, RecordRow, State } from "../api";
import { fetchBoard, fetchSnapshot } from "./api";
import { canAct, reduceSheet, sameIssue, type SheetEvent, type SheetItem, type SheetState } from "./waiting-sheet-state";
import {
  pruneWaitingSnoozes,
  readWaitingSnoozes,
  waitingSnoozeStorageKey,
  writeWaitingSnoozes,
  type WaitingSnoozeMap,
} from "./board";
import {
  buildWaitingQueue,
  GUIDANCE_UNCERTAIN_TEXT,
  isGuidanceUncertainError,
  botApprovalSignature,
  nextWaitingExpiryAt,
  resolvePinnedWaitingId,
  shouldFetchAgentWaiting,
  snoozeQueueItem,
  type WaitingQueueItem,
} from "./waiting-queue";

/** Fired across components in the same tab whenever the snooze map changes. */
export const WAITING_SNOOZE_EVENT = "nex-waiting-snooze-change";
/** Fired when WaitingSheet resolves an Agent item so an open TaskBoard refreshes once. */
export const WAITING_CLI_SYNC_EVENT = "nex-cli-waiting-sync";

// Request timestamps are non-negative. A team summary may omit the issue time.
const UNKNOWN_ISSUE_TIME = -1;
const LATER_NOTICE_MS = 6_000;
const DONE_NOTICE_MS = 1_800;
const MAX_TIMEOUT_MS = 2_147_483_000;
const EMPTY_APPROVALS: readonly RecordRow[] = [];
const EMPTY_BOARD_WAITING: readonly CliBoardWaitingItem[] = [];
const EMPTY_REQUESTS: readonly CliRequestView[] = [];
const EMPTY_SESSIONS: readonly CliSessionView[] = [];
const EMPTY_DEVICES: readonly CliDeviceView[] = [];

export interface LiveAgentWaitingFeed {
  synced: boolean;
  closed: string[];
  pendingKeys?: CliSessionKey[];
  retryWaiting?: () => void;
  scope: string;
  boardWaiting: readonly CliBoardWaitingItem[];
  requests: readonly CliRequestView[];
  sessions: readonly CliSessionView[];
  devices: readonly CliDeviceView[];
  workbenchTitles?: ReadonlyMap<CliSessionKey, string>;
}

export type NotificationBoardOutcome =
  | { status: "ok"; items: WaitingQueueItem[] }
  | { status: "timeout" }
  | { status: "error" }
  | { status: "aborted" };

type FetchOutcome<T> =
  | { status: "ok"; data: T }
  | { status: "aborted" }
  | { status: "error" };

interface InFlightRequest<T> {
  scope: string;
  controller: AbortController;
  promise: Promise<FetchOutcome<T>>;
  refreshAfter?: boolean;
}

interface AgentWaitingData {
  scope: string;
  boardWaiting: CliBoardWaitingItem[];
  boardLoaded: boolean;
}

function emptyAgentData(scope: string): AgentWaitingData {
  return {
    scope,
    boardWaiting: [],
    boardLoaded: false,
  };
}

export type WaitingTransientNotice =
  | { kind: "later"; count: number }
  | { kind: "done" }
  | null;

export interface UseWaitingQueueInput {
  enabled: boolean;
  serverReady: boolean;
  account: string;
  scope: string;
  agentSection: boolean;
  /** True while the mobile Agent workspace is active (uses live WS feed, zero HTTP fetches). */
  showingAgent: boolean;
  /** Live WebSocket feed pushed by CliAgentsWorkspace while mounted on mobile. */
  liveAgentFeed?: LiveAgentWaitingFeed | null;
  cliAgents: State["cliAgents"];
  approvals: readonly RecordRow[];
  bots: readonly RecordRow[];
  jobs?: readonly Job[];
  collaborations?: readonly BotCollaboration[];
}

export type SubmitResult = "submitOk" | "submitFailed" | "submitUnknown" | "submitGone" | "submitUncertain";

// Both surfaces use this dispatcher. Update the cursor synchronously so two
// taps in a single React batch cannot start two submissions.
export function useSheetMachine<T extends SheetItem>(
  scope: string, items: T[], synced: (item: T) => boolean, closed: string[], autoOpen = false, allItems = items,
) {
  const [state, setState] = useState<SheetState>({ open: false });
  const cursor = useRef(state);
  const list = useRef(items);
  const owner = useRef(scope);
  const send = useCallback((event: SheetEvent, queue = list.current) => {
    const next = reduceSheet(cursor.current, event, queue);
    if (next !== cursor.current) {
      cursor.current = next;
      setState(next);
    }
    return next;
  }, []);
  useLayoutEffect(() => {
    list.current = items;
    if (owner.current !== scope) {
      owner.current = scope;
      send({ type: "scope" });
    }
    const current = cursor.current;
    if (current.open) {
      send({ type: "queue", items: allItems, synced: synced(current.item as T), closed, at: Date.now() });
    } else if (autoOpen && items[0]?.inline) {
      send({ type: "open", item: items[0], at: Date.now() });
    }
  });
  useLayoutEffect(() => () => { cursor.current = { open: false, token: cursor.current.token }; }, []);
  useEffect(() => {
    if (!state.open || state.status !== "elsewhere") return;
    const until = state.until!;
    const timer = window.setTimeout(() => send({ type: "tick", token: state.token, at: Math.max(until, Date.now()) }),
      Math.max(0, until - Date.now()));
    return () => window.clearTimeout(timer);
  }, [state, send]);

  const begin = (token: number, guidance = false, verified = false) => {
    const current = cursor.current;
    if (!current.open || current.token !== token || !canAct(current, Date.now())) return false;
    const listed = allItems.find(item => item.id === current.item.id);
    if (listed ? !sameIssue(current.item, listed) : !verified || synced(current.item as T)) return false;
    send({ type: "submit", token, guidance, at: Date.now() });
    return true;
  };
  const finish = (token: number, type: SubmitResult) => {
    const current = cursor.current;
    if (!current.open || current.token !== token || current.status !== "submitting") return false;
    send({ type, token, at: Date.now() });
    return true;
  };
  const current = useCallback(() => cursor.current, []);
  return { state, item: state.open ? state.item as T : null, send, begin, finish, current };
}

// The lazy chunk or a minimized session may reveal the body later than readyAt.
export function useSheetLock(state: SheetState, visible = true) {
  const [unlocked, setUnlocked] = useState<number>();
  const token = visible && state.open && state.readyAt !== undefined ? state.token : undefined;
  useLayoutEffect(() => {
    setUnlocked(undefined);
    if (token === undefined) return;
    const timer = window.setTimeout(() => setUnlocked(token), 500);
    return () => window.clearTimeout(timer);
  }, [token]);
  return token === undefined || token !== unlocked || !canAct(state, Date.now());
}

export function uncertainText(sheet: SheetState): string {
  return sheet.open && sheet.guidance ? GUIDANCE_UNCERTAIN_TEXT : "请求已关闭，但操作结果还不确定";
}

export function submitErrorResult(cause: unknown, bot = false): SubmitResult {
  const code = cause && typeof cause === "object" && "code" in cause ? cause.code : undefined;
  if (code === "not_found") return "submitGone";
  if (code === "unknown") return "submitUncertain";
  if (bot && cause instanceof Error) {
    // runtime.decide uses a human-readable error instead of a CLI error code.
    if (cause.message === "审批已失效" || cause.message === "任务、权限或审批已变化"
        || cause.message === "设备授权已变化，请发送新的要求重新审批") return "submitGone";
    if (!("status" in cause)) return "submitUnknown";
  }
  return isGuidanceUncertainError(cause) ? "submitUnknown" : "submitFailed";
}

export async function submitSheetAnswer(answer: () => Promise<unknown>, finish: (result: SubmitResult) => boolean) {
  let result;
  try {
    result = await answer();
  } catch (cause) {
    const type = submitErrorResult(cause);
    if (!finish(type) || type === "submitGone" || type === "submitUncertain") return false;
    if (type === "submitUnknown") throw new Error("暂时无法确认是否送达");
    throw cause;
  }
  if (result && typeof result === "object" && "outcome" in result && result.outcome === "unknown") {
    finish("submitUncertain");
    return false;
  }
  return finish("submitOk");
}

export type WaitingRequestTarget = Pick<CliRequestView, "id" | "key" | "kind" | "tool" | "summary"> & { createdAt?: number };
function approvalIssue(row: RecordRow) {
  return JSON.stringify(["approval", row.id, row.argument_hash || botApprovalSignature(row)]);
}

function agentIssue(row: CliBoardWaitingItem) {
  return JSON.stringify([row.sessionKey, row.id, row.since]);
}

function sheetItemOf(entry: WaitingQueueItem, verifiedAgainst?: readonly CliBoardWaitingItem[]) {
  const kind = entry.side === "agent" && entry.boardItem.requestKind;
  const isDecide = entry.side === "agent" && entry.boardItem.kind === "decide";
  return {
    id: entry.id, createdAt: entry.since, entry, verifiedAgainst, verified: !!verifiedAgainst, lookup: entry.since === UNKNOWN_ISSUE_TIME,
    signature: entry.side === "bot"
      ? botApprovalSignature(entry.approval)
      : isDecide
        ? `decide:${entry.boardItem.dispatchId ?? ""}:${entry.collaboration?.questionId ?? ""}`
        : entry.sessionKey,
    inline: entry.canHandleInSheet && kind !== "secret-fill" && kind !== "secret-reveal",
    needsContent: entry.side === "agent" && !!entry.boardItem.requestId
      && (!entry.request || entry.request.createdAt !== entry.since || entry.request.key !== entry.sessionKey),
  };
}

export interface WaitingQueueController {
  items: WaitingQueueItem[];
  truncated: boolean;
  snoozedCount: number;
  trayItem: WaitingQueueItem | null;
  sheetOpen: boolean;
  sheetItem: WaitingQueueItem | null;
  sheet: SheetState;
  snapshotFailed: boolean;
  retryWaiting?: () => void;
  retryContent(): void;
  resetSheet(): void;
  beginSubmit(token: number, guidance: boolean): boolean;
  finishSubmit(token: number, result: SubmitResult, discuss?: boolean): boolean;
  workspaceChanged(reconnect?: boolean): void;
  hideApproval(approval: RecordRow): void;
  unhideApproval(approval: RecordRow): void;
  approvals: readonly RecordRow[];
  transientNotice: WaitingTransientNotice;
  openSheet(item?: WaitingQueueItem, opener?: HTMLElement | null, fresh?: WaitingQueueItem[]): void;
  openBoardItem(boardItem: CliBoardWaitingItem, request: CliRequestView | undefined, opener?: HTMLElement | null): boolean;
  openRequestItem(request: WaitingRequestTarget, opener?: HTMLElement | null): void;
  closeSheet(): void;
  snoozeItem(item: WaitingQueueItem): void;
  restoreAllSnoozed(): void;
  /** Fetches ONLY board waiting items with deduped in-flight sharing and timeout cap (for Android notification tap). */
  refreshBoardForNotification(timeoutMs?: number): Promise<NotificationBoardOutcome>;
}

export function useWaitingQueue({
  enabled,
  serverReady,
  account,
  scope,
  agentSection,
  showingAgent,
  liveAgentFeed,
  cliAgents,
  approvals: serverApprovals,
  bots,
  jobs,
  collaborations,
}: UseWaitingQueueInput): WaitingQueueController {
  const snoozeKey = waitingSnoozeStorageKey(scope);
  const [snoozes, setSnoozes] = useState<WaitingSnoozeMap>(() => readWaitingSnoozes(snoozeKey, Date.now()));
  const [agentData, setAgentData] = useState<AgentWaitingData>(() => emptyAgentData(scope));
  const [failedToken, setFailedToken] = useState<number>();
  const [hidden, setHidden] = useState<ReadonlySet<string>>(() => new Set());
  const [trayPinnedId, setTrayPinnedId] = useState<string | null>(null);
  const [transientNotice, setTransientNotice] = useState<WaitingTransientNotice>(null);
  const [expiryTick, setExpiryTick] = useState(0);

  const scopeRef = useRef(scope);
  const snoozeKeyRef = useRef(snoozeKey);
  snoozeKeyRef.current = snoozeKey;
  const snoozesRef = useRef(snoozes);
  snoozesRef.current = snoozes;
  const hiddenRef = useRef(hidden);
  hiddenRef.current = hidden;
  const approvals = useMemo(() => {
    if (!serverReady) return EMPTY_APPROVALS;
    void expiryTick;
    const now = Date.now();
    return serverApprovals.filter(row => !(Number(row.expires_at) > 0 && Number(row.expires_at) <= now)
      && !hidden.has(approvalIssue(row)));
  }, [serverReady, serverApprovals, hidden, expiryTick]);
  const approvalsRef = useRef(approvals);
  approvalsRef.current = approvals;
  const botsRef = useRef(bots);
  botsRef.current = bots;
  const jobsRef = useRef(jobs);
  jobsRef.current = jobs;
  const collaborationsRef = useRef(collaborations);
  collaborationsRef.current = collaborations;
  const liveFeedRef = useRef(liveAgentFeed);
  liveFeedRef.current = liveAgentFeed;

  const openerRef = useRef<HTMLElement | null>(null);
  const boardInFlightRef = useRef<InFlightRequest<CliBoardWaitingItem[]> | null>(null);
  const noticeTimerRef = useRef<number | undefined>(undefined);
  const trailingBoard = useRef<number | undefined>(undefined);
  const lastBoardAt = useRef(-Infinity);
  const clearNoticeTimer = useCallback(() => {
    if (noticeTimerRef.current !== undefined) {
      window.clearTimeout(noticeTimerRef.current);
      noticeTimerRef.current = undefined;
    }
  }, []);

  const cancelBoard = useCallback(() => {
    boardInFlightRef.current?.controller.abort();
    boardInFlightRef.current = null;
    window.clearTimeout(trailingBoard.current);
    trailingBoard.current = undefined;
  }, []);

  const showTransientNotice = useCallback((notice: WaitingTransientNotice) => {
    clearNoticeTimer();
    setTransientNotice(notice);
    if (!notice) return;
    const ms = notice.kind === "later" ? LATER_NOTICE_MS : DONE_NOTICE_MS;
    noticeTimerRef.current = window.setTimeout(() => {
      noticeTimerRef.current = undefined;
      setTransientNotice(null);
    }, ms);
  }, [clearNoticeTimer]);

  // Reset all cached state when switching accounts or workspaces.
  const accountRef = useRef(account);
  useLayoutEffect(() => {
    if (scopeRef.current === scope && accountRef.current === account) return;
    accountRef.current = account;
    scopeRef.current = scope;
    cancelBoard();
    clearNoticeTimer();
    lastBoardAt.current = -Infinity;
    setHidden(new Set());
    setFailedToken(undefined);
    setAgentData(emptyAgentData(scope));
    setTrayPinnedId(null);
    setTransientNotice(null);
    openerRef.current = null;
    setSnoozes(readWaitingSnoozes(waitingSnoozeStorageKey(scope), Date.now()));
  }, [scope, account, cancelBoard, clearNoticeTimer]);

  useEffect(() => () => {
    cancelBoard();
    clearNoticeTimer();
  }, [cancelBoard, clearNoticeTimer]);

  // Sync snoozes written by TaskBoard or another tab.
  useEffect(() => {
    if (!enabled) return;
    const sync = () => {
      setSnoozes(readWaitingSnoozes(snoozeKeyRef.current, Date.now()));
    };
    const onStorage = (event: StorageEvent) => {
      if (event.key === null || event.key === snoozeKeyRef.current) sync();
    };
    window.addEventListener(WAITING_SNOOZE_EVENT, sync);
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener(WAITING_SNOOZE_EVENT, sync);
      window.removeEventListener("storage", onStorage);
    };
  }, [enabled]);


  /** Shared, deduped board fetch (GET /api/cli-agents/board). Identical concurrent calls share one request. */
  const fetchBoardShared = useCallback(function getBoard(afterChange = false): Promise<FetchOutcome<CliBoardWaitingItem[]>> {
    const currentScope = scopeRef.current;
    if (!agentSection) {
      return Promise.resolve({ status: "ok", data: [] });
    }
    const existing = boardInFlightRef.current;
    if (existing && existing.scope === currentScope) {
      if (afterChange) existing.refreshAfter = true;
      return existing.promise;
    }
    const controller = new AbortController();
    lastBoardAt.current = Date.now();
    window.clearTimeout(trailingBoard.current);
    trailingBoard.current = undefined;
    const promise: Promise<FetchOutcome<CliBoardWaitingItem[]>> = fetchBoard(controller.signal)
      .then((board): FetchOutcome<CliBoardWaitingItem[]> => {
        if (controller.signal.aborted || scopeRef.current !== currentScope) {
          return { status: "aborted" };
        }
        // Rule: non-array waiting payload keeps previous data, never clears to 0.
        if (!Array.isArray(board.waiting)) {
          return { status: "error" };
        }
        setAgentData({ scope: currentScope, boardWaiting: board.waiting, boardLoaded: true });
        return { status: "ok", data: board.waiting };
      })
      .catch((): FetchOutcome<CliBoardWaitingItem[]> => {
        if (controller.signal.aborted || scopeRef.current !== currentScope) {
          return { status: "aborted" };
        }
        return { status: "error" };
      })
      .finally(() => {
        if (boardInFlightRef.current?.controller === controller) {
          const { refreshAfter } = boardInFlightRef.current;
          boardInFlightRef.current = null;
          if (refreshAfter && document.visibilityState !== "hidden") void getBoard();
        }
      });

    boardInFlightRef.current = { scope: currentScope, controller, promise };
    return promise;
  }, [agentSection]);

  const refreshBoardForNotification = useCallback(async (timeoutMs = 1_500): Promise<NotificationBoardOutcome> => {
    const currentScope = scopeRef.current;
    const activeLive = showingAgent && liveFeedRef.current && liveFeedRef.current.scope === currentScope ? liveFeedRef.current : null;
    if (activeLive?.synced) {
      const now = Date.now();
      const items = buildWaitingQueue({
        boardWaiting: activeLive.boardWaiting.filter(row => !hiddenRef.current.has(agentIssue(row))),
        requests: activeLive.requests,
        sessions: activeLive.sessions,
        devices: activeLive.devices,
        workbenchTitles: activeLive.workbenchTitles,
        approvals: approvalsRef.current,
        bots: botsRef.current,
        jobs: jobsRef.current,
        collaborations: collaborationsRef.current,
        snoozes: snoozesRef.current,
        now,
      }).items;
      return { status: "ok", items };
    }

    const boardPromise = fetchBoardShared();
    let timerId: number | undefined;
    const outcome = await Promise.race<FetchOutcome<CliBoardWaitingItem[]> | { status: "timeout" }>([
      boardPromise,
      new Promise<{ status: "timeout" }>((resolve) => {
        timerId = window.setTimeout(() => resolve({ status: "timeout" }), timeoutMs);
      }),
    ]);
    if (timerId !== undefined) window.clearTimeout(timerId);
    if (outcome.status !== "ok") {
      return { status: outcome.status };
    }
    const items = buildWaitingQueue({
      boardWaiting: outcome.data.filter(row => !hiddenRef.current.has(agentIssue(row))),
      approvals: approvalsRef.current,
      bots: botsRef.current,
      jobs: jobsRef.current,
      collaborations: collaborationsRef.current,
      snoozes: snoozesRef.current,
      now: Date.now(),
    }).items;
    return { status: "ok", items };
  }, [fetchBoardShared, showingAgent]);

  const activeLive = liveAgentFeed && liveAgentFeed.scope === scope ? liveAgentFeed : null;
  const wantAgentOnBotTab = enabled && serverReady && agentSection && !showingAgent && shouldFetchAgentWaiting(cliAgents);
  // Load when the first pending session appears. Further changes (including
  // count changes) arrive through workspace hints and share the same throttle.
  useEffect(() => {
    if (wantAgentOnBotTab) void fetchBoardShared();
    else if (enabled && serverReady && !showingAgent) {
      setAgentData(prev => prev.boardWaiting.length || prev.boardLoaded ? emptyAgentData(scope) : prev);
    }
    return cancelBoard;
  }, [enabled, serverReady, showingAgent, wantAgentOnBotTab, account, scope, fetchBoardShared, cancelBoard]);

  // Change hints are independent of session counts: a second request in
  // the same session need not change either count. Coalesce the trailing hint.
  const workspaceChanged = useCallback((immediate = false) => {
    if (!wantAgentOnBotTab || document.visibilityState === "hidden") return;
    const delay = immediate ? 0 : lastBoardAt.current + 3_000 - Date.now();
    if (delay <= 0) {
      void fetchBoardShared(true);
    } else if (trailingBoard.current === undefined) {
      trailingBoard.current = window.setTimeout(() => {
        trailingBoard.current = undefined;
        if (document.visibilityState !== "hidden") void fetchBoardShared(true);
      }, delay);
    }
  }, [wantAgentOnBotTab, fetchBoardShared]);
  useEffect(() => {
    if (!wantAgentOnBotTab) return;
    const onVisible = () => workspaceChanged(true);
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [wantAgentOnBotTab, workspaceChanged]);

  const activeAgentData = agentData.scope === scope ? agentData : emptyAgentData(scope);

  // Compute current queue; expiryTick wakes this up once at the exact next snooze/request expiry.
  const live = showingAgent ? activeLive : null;
  const board = showingAgent ? live?.boardWaiting ?? EMPTY_BOARD_WAITING : activeAgentData.boardWaiting;
  const boardRef = useRef(board);
  boardRef.current = board;
  const effectiveRequests = live?.requests ?? EMPTY_REQUESTS;
  const { queue, allItems, now } = useMemo(() => {
    const now = Date.now();
    void expiryTick;
    const boardWaiting = board.filter(row => !hidden.has(agentIssue(row)));
    const input = {
      boardWaiting, requests: effectiveRequests, sessions: live?.sessions ?? EMPTY_SESSIONS,
      devices: live?.devices ?? EMPTY_DEVICES, workbenchTitles: live?.workbenchTitles, approvals, bots, jobs, collaborations, now,
    };
    // Only the visible queue is capped and snoozed. Explicit opens and
    // closure checks must also see pending requests outside that window.
    const queue = buildWaitingQueue({ ...input, boardWaiting: boardWaiting.slice(0, BOARD_MAX_WAITING), snoozes });
    const all = boardWaiting.length > BOARD_MAX_WAITING || Object.keys(snoozes).length
      ? buildWaitingQueue({ ...input, snoozes: {} }) : queue;
    return { now, queue, allItems: all.items.map(entry => sheetItemOf(entry)) };
  }, [board, live, effectiveRequests, approvals, bots, jobs, collaborations, snoozes, expiryTick, hidden]);

  const items = useMemo(() => queue.items.map(entry => sheetItemOf(entry)), [queue.items]);
  const boardComplete = serverReady && board.length < BOARD_MAX_WAITING && (!wantAgentOnBotTab || activeAgentData.boardLoaded);
  const machine = useSheetMachine(JSON.stringify([enabled, account, scope]), items,
    ({ entry, verifiedAgainst }) => entry.side === "bot" ? serverReady : verifiedAgainst !== board && (showingAgent
      ? !!activeLive?.synced && !activeLive.pendingKeys?.includes(entry.sessionKey)
      : boardComplete),
    showingAgent ? activeLive?.closed ?? [] : [], false, allItems);
  const { state: sheet, send } = machine;
  const sheetItem = machine.item?.entry ?? null;
  const sheetExpiry = sheet.open && (sheet.status === "ready" || (sheet.status === "submitting" && !sheet.closed))
    ? sheetItem?.side === "bot" ? Number(sheetItem.approval.expires_at) : sheetItem?.request?.expiresAt
    : undefined;

  const refreshRef = useRef(workspaceChanged);
  refreshRef.current = workspaceChanged;
  const hide = useCallback((signature: string) => {
    if (scopeRef.current !== scope || accountRef.current !== account) return;
    const next = new Set(hiddenRef.current).add(signature);
    hiddenRef.current = next;
    setHidden(next);
    refreshRef.current(true);
  }, [scope, account]);
  const unhide = useCallback((signature: string) => {
    if (scopeRef.current !== scope || accountRef.current !== account) return;
    if (!hiddenRef.current.has(signature)) return;
    const next = new Set(hiddenRef.current);
    next.delete(signature);
    hiddenRef.current = next;
    setHidden(next);
    refreshRef.current(true);
  }, [scope, account]);
  const retire = useCallback((item: WaitingQueueItem, inferredGone = false) => {
    if (item.side === "agent" && inferredGone) {
      // Another device can release its claim. Only drop the stale board row,
      // never blacklist that issue across authoritative refreshes.
      const issue = agentIssue(item.boardItem);
      setAgentData(previous => ({ ...previous, boardWaiting: previous.boardWaiting.filter(row => agentIssue(row) !== issue) }));
      refreshRef.current(true);
    } else {
      hide(item.side === "bot" ? approvalIssue(item.approval) : agentIssue(item.boardItem));
    }
    if (item.side === "agent") {
      window.dispatchEvent(new CustomEvent(WAITING_CLI_SYNC_EVENT, {
        detail: { key: item.sessionKey, id: item.boardItem.requestId, createdAt: item.since, inferredGone },
      }));
    }
  }, [hide]);
  const expireSheet = useCallback(() => {
    if (!sheetItem || !sheet.open || machine.current().token !== sheet.token || !machine.current().open) return;
    send({ type: "queue", items: allItems, synced: false, closed: [sheetItem.id], at: Date.now() });
    retire(sheetItem);
  }, [sheetItem, sheet, machine.current, send, allItems, retire]);

  // Schedule a single wake-up timer at the exact next snooze or request expiration (never polling every second).
  const queueExpiry = useMemo(
    () => nextWaitingExpiryAt({ snoozes: enabled ? snoozes : {}, requests: effectiveRequests, approvals, now }),
    [enabled, snoozes, effectiveRequests, approvals, now],
  );
  const nextExpiry = sheetExpiry ? Math.min(sheetExpiry, queueExpiry ?? Infinity) : queueExpiry;
  useEffect(() => {
    if (nextExpiry === null) return;
    const delay = Math.min(Math.max(1, nextExpiry - Date.now()), MAX_TIMEOUT_MS);
    const timer = window.setTimeout(() => {
      const currentNow = Date.now();
      if (sheetExpiry && sheetExpiry <= currentNow) expireSheet();
      const pruned = pruneWaitingSnoozes(snoozesRef.current, currentNow);
      if (enabled && Object.keys(pruned).length !== Object.keys(snoozesRef.current).length) {
        writeWaitingSnoozes(snoozeKeyRef.current, pruned, currentNow);
        snoozesRef.current = pruned;
        setSnoozes(pruned);
      }
      setExpiryTick((tick) => tick + 1);
    }, delay);
    return () => window.clearTimeout(timer);
  }, [enabled, nextExpiry, sheetExpiry, expireSheet]);

  // Keep tray item pinned until resolved/snoozed.
  // Do not lock onto a Bot approval before the initial Agent fetch settles, so the true oldest item wins.
  const waitingInitialAgent = wantAgentOnBotTab && !activeAgentData.boardLoaded;
  const effectiveTrayId = waitingInitialAgent
    ? (queue.items[0]?.id ?? null)
    : resolvePinnedWaitingId(queue.items, trayPinnedId);
  useEffect(() => {
    if (!waitingInitialAgent && effectiveTrayId !== trayPinnedId) setTrayPinnedId(effectiveTrayId);
  }, [waitingInitialAgent, effectiveTrayId, trayPinnedId]);
  const trayItem = useMemo(
    () => (effectiveTrayId ? queue.items.find((entry) => entry.id === effectiveTrayId) ?? null : null),
    [queue.items, effectiveTrayId],
  );

  // Clear any transient notice as soon as a visible waiting item appears.
  useEffect(() => {
    if (queue.items.length > 0 && transientNotice) {
      showTransientNotice(null);
    }
  }, [queue.items.length, transientNotice, showTransientNotice]);

  const loading = sheet.open && sheet.status === "loading" && sheetItem?.side === "agent" ? sheetItem : null;
  const [attempt, retry] = useState(0);

  // Keep fetched content on this opening only. Background board updates never
  // trigger another fetch or lend a previous issuance its replacement's body.
  useEffect(() => {
    if (!loading || !sheet.open) return;
    const { token } = sheet;
    const controller = new AbortController();
    void Promise.resolve().then(async () => {
      if (controller.signal.aborted) return;
      const snap = await fetchSnapshot(controller.signal);
      if (controller.signal.aborted) return;
      const now = Date.now();
      const request = snap.requests.find(row => row.id === loading.boardItem.requestId && row.key === loading.sessionKey
        && (loading.since === UNKNOWN_ISSUE_TIME || row.createdAt === loading.since) && row.expiresAt > now
        && !hiddenRef.current.has(agentIssue({ ...loading.boardItem, since: row.createdAt })));
      if (!request) {
        send({ type: "missing", token });
        return;
      }
      const [entry] = buildWaitingQueue({
        boardWaiting: [{ ...loading.boardItem, since: request.createdAt }], requests: [request], sessions: snap.sessions, devices: snap.devices,
        snoozes: {}, now,
      }).items;
      send({ type: "content", token, id: loading.id, createdAt: request.createdAt, at: now }, [sheetItemOf(entry, boardRef.current)]);
    }).catch(() => {
      if (!controller.signal.aborted) setFailedToken(token);
    });
    return () => controller.abort();
  }, [loading, sheet, attempt, send]);

  useEffect(() => {
    if (sheet.open || !openerRef.current) return;
    const opener = openerRef.current;
    openerRef.current = null;
    const frame = window.requestAnimationFrame(() => {
      const target = opener.isConnected ? opener : opener.classList.contains("waiting-tray")
        ? document.querySelector<HTMLElement>(".waiting-tray") : null;
      target?.focus({ preventScroll: true });
    });
    return () => window.cancelAnimationFrame(frame);
  }, [sheet.open]);

  const openSheet: WaitingQueueController["openSheet"] = (entry = trayItem ?? undefined, opener, fresh) => {
    if (!entry) return;
    openerRef.current = opener === undefined
      ? document.activeElement instanceof HTMLElement ? document.activeElement : null
      : opener;
    const targets = fresh?.map(row => sheetItemOf(row)) ?? allItems;
    const target = sheetItemOf(entry);
    const existing = targets.find(row => sameIssue(row, target));
    const item = existing ?? target;
    if (!existing && entry.side === "agent" && entry.boardItem.requestId) {
      item.lookup = true;
      item.needsContent = true;
    }
    send({ type: "open", item, at: Date.now() }, targets);
  };

  const openBoardItem: WaitingQueueController["openBoardItem"] = (row, request, opener) => {
    const [target] = buildWaitingQueue({
      boardWaiting: [row],
      requests: request && request.createdAt === row.since && request.key === row.sessionKey ? [request] : [],
      collaborations: collaborationsRef.current,
      snoozes: {},
      now: Date.now(),
    }).items;
    if (!target || (row.kind === "decide" && !target.canHandleInSheet)) return false;
    openSheet(target, opener);
    return true;
  };
  const openRequestItem: WaitingQueueController["openRequestItem"] = (request, opener) => {
    openBoardItem({
      id: "request:" + request.id, sessionKey: request.key, sessionTitle: request.tool || "Agent 会话",
      kind: "request", text: request.summary || request.tool || "等待审批", since: request.createdAt ?? UNKNOWN_ISSUE_TIME,
      requestId: request.id, requestKind: request.kind, tool: request.tool,
    }, undefined, opener);
  };

  const beginSubmit = (token: number, guidance: boolean) => {
    if (!sheetItem) return false;
    if (sheetExpiry && sheetExpiry <= Date.now()) {
      expireSheet();
      return false;
    }
    return machine.begin(token, guidance, !!machine.item?.verifiedAgainst);
  };
  const finishSubmit = (token: number, result: SubmitResult, discuss = false) => {
    if (!sheetItem || !machine.finish(token, result)) return false;
    if (result === "submitOk" || result === "submitGone" || result === "submitUncertain") retire(sheetItem, result === "submitGone");
    if (result === "submitOk") {
      if (!queue.items.some(row => row.id !== sheetItem.id)) showTransientNotice({ kind: "done" });
      if (discuss) send({ type: "dismiss" });
    }
    return true;
  };

  const snoozeItem = (item: WaitingQueueItem) => {
    const currentNow = Date.now();
    if (sheet.open && sameIssue(sheet.item, sheetItemOf(item))) {
      send({ type: "submitOk", token: sheet.token, at: currentNow }, items.filter(row => row.id !== item.id));
    }
    const nextMap = snoozeQueueItem(snoozesRef.current, item, currentNow);
    writeWaitingSnoozes(snoozeKeyRef.current, nextMap, currentNow);
    snoozesRef.current = nextMap;
    setSnoozes(nextMap);
    window.dispatchEvent(new Event(WAITING_SNOOZE_EVENT));
    workspaceChanged(true);

    const remaining = queue.items.filter((entry) => entry.id !== item.id);
    if (remaining.length === 0) {
      showTransientNotice({ kind: "later", count: queue.snoozedCount + 1 });
    }
  };
  const restoreAllSnoozed = useCallback(() => {
    writeWaitingSnoozes(snoozeKeyRef.current, {}, Date.now());
    snoozesRef.current = {};
    setSnoozes({});
    showTransientNotice(null);
    window.dispatchEvent(new Event(WAITING_SNOOZE_EVENT));
  }, [showTransientNotice]);

  return {
    ...queue, trayItem, sheet, sheetOpen: sheet.open, sheetItem, transientNotice, approvals,
    openSheet, openBoardItem, openRequestItem, beginSubmit, finishSubmit, workspaceChanged,
    retryWaiting: sheetItem?.side === "agent" && live?.pendingKeys?.includes(sheetItem.sessionKey) ? live.retryWaiting : undefined,
    snapshotFailed: sheet.open && failedToken === sheet.token,
    retryContent: () => { setFailedToken(undefined); retry(n => n + 1); },
    resetSheet: () => { openerRef.current = null; send({ type: "scope" }); },
    closeSheet: () => send({ type: "dismiss" }),
    hideApproval: approval => hide(approvalIssue(approval)),
    unhideApproval: approval => unhide(approvalIssue(approval)),
    snoozeItem, restoreAllSnoozed, refreshBoardForNotification,
  };
}
