// Mobile-only on-demand data controller for the "等你处理" floating tray,
// shared action sheet, and Android notification interception.
// Keeps AgentDesktop thin and never mounts CliAgentsWorkspace on the Bot tab.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  CliDeviceView,
  CliRequestView,
  CliSessionKey,
  CliSessionView,
} from "../../../shared/cli-agents";
import type { CliBoardWaitingItem } from "../../../shared/cli-board";
import type { Job, RecordRow, State } from "../api";
import { fetchBoard, fetchSnapshot } from "./api";
import {
  pruneWaitingSnoozes,
  readWaitingSnoozes,
  waitingSnoozeStorageKey,
  writeWaitingSnoozes,
  type WaitingSnoozeMap,
} from "./board";
import {
  buildWaitingQueue,
  nextAutoAdvanceSheetItem,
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

const LATER_NOTICE_MS = 6_000;
const DONE_NOTICE_MS = 1_800;
const MAX_TIMEOUT_MS = 2_147_483_000;
const EMPTY_BOARD_WAITING: readonly CliBoardWaitingItem[] = [];
const EMPTY_REQUESTS: readonly CliRequestView[] = [];
const EMPTY_SESSIONS: readonly CliSessionView[] = [];
const EMPTY_DEVICES: readonly CliDeviceView[] = [];

export interface LiveAgentWaitingFeed {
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
}

interface AgentWaitingData {
  scope: string;
  boardWaiting: CliBoardWaitingItem[];
  requests: CliRequestView[];
  sessions: CliSessionView[];
  devices: CliDeviceView[];
  workbenchTitles: ReadonlyMap<CliSessionKey, string>;
  boardLoaded: boolean;
  snapshotLoaded: boolean;
  snapshotFailed: boolean;
}

function emptyAgentData(scope: string): AgentWaitingData {
  return {
    scope,
    boardWaiting: [],
    requests: [],
    sessions: [],
    devices: [],
    workbenchTitles: new Map(),
    boardLoaded: false,
    snapshotLoaded: false,
    snapshotFailed: false,
  };
}

export type WaitingTransientNotice =
  | { kind: "later"; count: number }
  | { kind: "done" }
  | null;

export interface UseWaitingQueueInput {
  enabled: boolean;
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
}

export interface WaitingQueueController {
  items: WaitingQueueItem[];
  truncated: boolean;
  snoozedCount: number;
  trayItem: WaitingQueueItem | null;
  sheetOpen: boolean;
  sheetItem: WaitingQueueItem | null;
  sheetItemResolvedElsewhere: WaitingQueueItem | null;
  sheetGuidanceFailedItem: WaitingQueueItem | null;
  snapshotLoading: boolean;
  snapshotFailed: boolean;
  transientNotice: WaitingTransientNotice;
  openSheet(item?: WaitingQueueItem, opener?: HTMLElement | null): void;
  openBoardItem(boardItem: CliBoardWaitingItem, request: CliRequestView | undefined, opener?: HTMLElement | null): void;
  openRequestItem(request: CliRequestView, opener?: HTMLElement | null): void;
  closeSheet(): void;
  snoozeItem(item: WaitingQueueItem): void;
  restoreAllSnoozed(): void;
  markResolvedLocally(item: WaitingQueueItem): void;
  beginGuidanceAction(itemId: string): void;
  failGuidanceAction(item: WaitingQueueItem): void;
  /** Called when a guidance (discuss/skip) call hits network timeout/drop. Returns true if the request already closed (sheet switched to uncertain-guidance state). */
  noteGuidanceUncertain(item: WaitingQueueItem): boolean;
  endGuidanceAction(itemId: string): void;
  /** Fetches ONLY board waiting items with deduped in-flight sharing and timeout cap (for Android notification tap). */
  refreshBoardForNotification(timeoutMs?: number): Promise<NotificationBoardOutcome>;
}

export function useWaitingQueue({
  enabled,
  scope,
  agentSection,
  showingAgent,
  liveAgentFeed,
  cliAgents,
  approvals,
  bots,
  jobs,
}: UseWaitingQueueInput): WaitingQueueController {
  const snoozeKey = waitingSnoozeStorageKey(scope);
  const [snoozes, setSnoozes] = useState<WaitingSnoozeMap>(() => readWaitingSnoozes(snoozeKey, Date.now()));
  const [agentData, setAgentData] = useState<AgentWaitingData>(() => emptyAgentData(scope));
  const [snapshotLoading, setSnapshotLoading] = useState(false);
  const [trayPinnedId, setTrayPinnedId] = useState<string | null>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  const [sheetPinnedId, setSheetPinnedId] = useState<string | null>(null);
  const [sheetResolvedElsewhere, setSheetResolvedElsewhere] = useState<WaitingQueueItem | null>(null);
  const [sheetGuidanceFailed, setSheetGuidanceFailed] = useState<WaitingQueueItem | null>(null);
  const [transientNotice, setTransientNotice] = useState<WaitingTransientNotice>(null);
  const [expiryTick, setExpiryTick] = useState(0);

  const scopeRef = useRef(scope);
  const snoozeKeyRef = useRef(snoozeKey);
  snoozeKeyRef.current = snoozeKey;
  const snoozesRef = useRef(snoozes);
  snoozesRef.current = snoozes;
  const approvalsRef = useRef(approvals);
  approvalsRef.current = approvals;
  const botsRef = useRef(bots);
  botsRef.current = bots;
  const jobsRef = useRef(jobs);
  jobsRef.current = jobs;
  const liveFeedRef = useRef(liveAgentFeed);
  liveFeedRef.current = liveAgentFeed;

  const openerRef = useRef<HTMLElement | null>(null);
  const boardInFlightRef = useRef<InFlightRequest<CliBoardWaitingItem[]> | null>(null);
  const snapshotInFlightRef = useRef<InFlightRequest<boolean> | null>(null);
  const noticeTimerRef = useRef<number | undefined>(undefined);
  const elsewhereTimerRef = useRef<number | undefined>(undefined);
  const locallyHandledIdsRef = useRef(new Set<string>());
  const guidanceInFlightIdRef = useRef<string | null>(null);
  const guidanceUncertainItemRef = useRef<WaitingQueueItem | null>(null);
  const lastSheetItemRef = useRef<WaitingQueueItem | null>(null);

  const clearNoticeTimer = useCallback(() => {
    if (noticeTimerRef.current !== undefined) {
      window.clearTimeout(noticeTimerRef.current);
      noticeTimerRef.current = undefined;
    }
  }, []);

  const clearElsewhereTimer = useCallback(() => {
    if (elsewhereTimerRef.current !== undefined) {
      window.clearTimeout(elsewhereTimerRef.current);
      elsewhereTimerRef.current = undefined;
    }
  }, []);

  const abortAllInFlight = useCallback(() => {
    boardInFlightRef.current?.controller.abort();
    boardInFlightRef.current = null;
    snapshotInFlightRef.current?.controller.abort();
    snapshotInFlightRef.current = null;
    setSnapshotLoading(false);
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
  useEffect(() => {
    if (scopeRef.current === scope) return;
    scopeRef.current = scope;
    abortAllInFlight();
    clearNoticeTimer();
    clearElsewhereTimer();
    locallyHandledIdsRef.current.clear();
    guidanceInFlightIdRef.current = null;
    guidanceUncertainItemRef.current = null;
    lastSheetItemRef.current = null;
    setAgentData(emptyAgentData(scope));
    setTrayPinnedId(null);
    setSheetOpen(false);
    setSheetPinnedId(null);
    setSheetResolvedElsewhere(null);
    setSheetGuidanceFailed(null);
    setTransientNotice(null);
    setSnoozes(readWaitingSnoozes(waitingSnoozeStorageKey(scope), Date.now()));
  }, [scope, abortAllInFlight, clearNoticeTimer, clearElsewhereTimer]);

  useEffect(() => () => {
    abortAllInFlight();
    clearNoticeTimer();
    clearElsewhereTimer();
  }, [abortAllInFlight, clearNoticeTimer, clearElsewhereTimer]);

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

  const agentDataRef = useRef(agentData);
  agentDataRef.current = agentData;

  /** Shared, deduped board fetch (GET /api/cli-agents/board). Identical concurrent calls share one request. */
  const fetchBoardShared = useCallback((): Promise<FetchOutcome<CliBoardWaitingItem[]>> => {
    const currentScope = scopeRef.current;
    if (!agentSection) {
      return Promise.resolve({ status: "ok", data: [] });
    }
    const existing = boardInFlightRef.current;
    if (existing && existing.scope === currentScope) {
      return existing.promise;
    }
    const controller = new AbortController();
    const promise: Promise<FetchOutcome<CliBoardWaitingItem[]>> = fetchBoard(controller.signal)
      .then((board): FetchOutcome<CliBoardWaitingItem[]> => {
        if (controller.signal.aborted || scopeRef.current !== currentScope) {
          return { status: "aborted" };
        }
        // Rule: non-array waiting payload keeps previous data, never clears to 0.
        if (!Array.isArray(board.waiting)) {
          return { status: "error" };
        }
        const prev = agentDataRef.current.scope === currentScope
          ? agentDataRef.current
          : emptyAgentData(currentScope);
        const nextData: AgentWaitingData = {
          ...prev,
          scope: currentScope,
          boardWaiting: board.waiting,
          boardLoaded: true,
        };
        agentDataRef.current = nextData;
        setAgentData(nextData);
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
          boardInFlightRef.current = null;
        }
      });

    boardInFlightRef.current = { scope: currentScope, controller, promise };
    return promise;
  }, [agentSection]);

  /** Shared, deduped snapshot fetch (GET /api/cli-agents), invoked ONLY on-demand when opening an Agent sheet on Bot tab. */
  const fetchSnapshotShared = useCallback((): Promise<FetchOutcome<boolean>> => {
    const currentScope = scopeRef.current;
    if (!agentSection) {
      return Promise.resolve({ status: "ok", data: true });
    }
    const existing = snapshotInFlightRef.current;
    if (existing && existing.scope === currentScope) {
      return existing.promise;
    }
    const controller = new AbortController();
    setSnapshotLoading(true);
    const promise: Promise<FetchOutcome<boolean>> = fetchSnapshot(controller.signal)
      .then((snap): FetchOutcome<boolean> => {
        if (controller.signal.aborted || scopeRef.current !== currentScope) {
          return { status: "aborted" };
        }
        const prev = agentDataRef.current.scope === currentScope
          ? agentDataRef.current
          : emptyAgentData(currentScope);
        const titles = new Map<CliSessionKey, string>();
        for (const wb of snap.workbench) {
          if (wb.sessionKey && wb.title.trim()) titles.set(wb.sessionKey, wb.title.trim());
        }
        const nextData: AgentWaitingData = {
          ...prev,
          scope: currentScope,
          requests: snap.requests,
          sessions: snap.sessions,
          devices: snap.devices,
          workbenchTitles: titles,
          snapshotLoaded: true,
          snapshotFailed: false,
        };
        agentDataRef.current = nextData;
        setAgentData(nextData);
        return { status: "ok", data: true };
      })
      .catch((): FetchOutcome<boolean> => {
        if (controller.signal.aborted || scopeRef.current !== currentScope) {
          return { status: "aborted" };
        }
        const prev = agentDataRef.current.scope === currentScope
          ? agentDataRef.current
          : emptyAgentData(currentScope);
        if (!prev.snapshotLoaded) {
          const nextData: AgentWaitingData = { ...prev, scope: currentScope, snapshotFailed: true };
          agentDataRef.current = nextData;
          setAgentData(nextData);
        }
        return { status: "error" };
      })
      .finally(() => {
        if (snapshotInFlightRef.current?.controller === controller) {
          snapshotInFlightRef.current = null;
          setSnapshotLoading(false);
        }
      });

    snapshotInFlightRef.current = { scope: currentScope, controller, promise };
    return promise;
  }, [agentSection]);

  const refreshBoardForNotification = useCallback(async (timeoutMs = 1_500): Promise<NotificationBoardOutcome> => {
    const currentScope = scopeRef.current;
    const activeLive = liveFeedRef.current && liveFeedRef.current.scope === currentScope ? liveFeedRef.current : null;
    if (activeLive) {
      const now = Date.now();
      const items = buildWaitingQueue({
        boardWaiting: activeLive.boardWaiting,
        requests: activeLive.requests,
        sessions: activeLive.sessions,
        devices: activeLive.devices,
        workbenchTitles: activeLive.workbenchTitles,
        approvals: approvalsRef.current,
        bots: botsRef.current,
        jobs: jobsRef.current,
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
    const data = agentDataRef.current.scope === currentScope
      ? agentDataRef.current
      : emptyAgentData(currentScope);
    const items = buildWaitingQueue({
      boardWaiting: outcome.data,
      requests: data.requests,
      sessions: data.sessions,
      devices: data.devices,
      workbenchTitles: data.workbenchTitles,
      approvals: approvalsRef.current,
      bots: botsRef.current,
      jobs: jobsRef.current,
      snoozes: snoozesRef.current,
      now: Date.now(),
    }).items;
    return { status: "ok", items };
  }, [fetchBoardShared]);

  const activeLive = liveAgentFeed && liveAgentFeed.scope === scope ? liveAgentFeed : null;
  const useLiveFeed = showingAgent || Boolean(activeLive);
  const wantAgentOnBotTab = enabled && agentSection && !showingAgent && !useLiveFeed && shouldFetchAgentWaiting(cliAgents);
  const agentCountKey = wantAgentOnBotTab ? `${cliAgents?.needsYou ?? 0}:${cliAgents?.waiting ?? 0}` : "0:0";

  // On Bot tab: fetch ONLY board waiting items when needsYou > 0 or waiting > 0; clear when Core explicitly reports 0.
  // On Agent tab (showingAgent === true): never fire HTTP fetches; CliAgentsWorkspace provides live WS data.
  useEffect(() => {
    if (!enabled || !agentSection || showingAgent || useLiveFeed) return;
    if (!wantAgentOnBotTab) {
      abortAllInFlight();
      setAgentData((prev) => (prev.boardWaiting.length || prev.requests.length
        ? { ...prev, boardWaiting: [], requests: [], boardLoaded: true }
        : prev));
      return;
    }
    void fetchBoardShared();
  }, [enabled, agentSection, showingAgent, useLiveFeed, wantAgentOnBotTab, agentCountKey, scope, fetchBoardShared, abortAllInFlight]);

  // Refetch board ONLY on Bot tab when returning to foreground and wantAgentOnBotTab is true.
  useEffect(() => {
    if (!enabled || !agentSection || showingAgent || useLiveFeed) return;
    const onVisible = () => {
      if (document.visibilityState === "visible" && wantAgentOnBotTab) {
        void fetchBoardShared();
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [enabled, agentSection, showingAgent, useLiveFeed, wantAgentOnBotTab, fetchBoardShared]);

  const activeAgentData = agentData.scope === scope ? agentData : emptyAgentData(scope);

  // Compute current queue; expiryTick wakes this up once at the exact next snooze/request expiry.
  const { queue, effectiveRequests, now } = useMemo(() => {
    const currentNow = Date.now();
    void expiryTick;
    if (useLiveFeed) {
      const liveBoard = activeLive?.boardWaiting ?? EMPTY_BOARD_WAITING;
      const liveRequests = activeLive?.requests ?? EMPTY_REQUESTS;
      const liveSessions = activeLive?.sessions ?? EMPTY_SESSIONS;
      const liveDevices = activeLive?.devices ?? EMPTY_DEVICES;
      return {
        now: currentNow,
        effectiveRequests: liveRequests,
        queue: buildWaitingQueue({
          boardWaiting: liveBoard,
          requests: liveRequests,
          sessions: liveSessions,
          devices: liveDevices,
          workbenchTitles: activeLive?.workbenchTitles,
          approvals,
          bots,
          jobs,
          snoozes,
          now: currentNow,
        }),
      };
    }
    return {
      now: currentNow,
      effectiveRequests: activeAgentData.requests,
      queue: buildWaitingQueue({
        boardWaiting: activeAgentData.boardWaiting,
        requests: activeAgentData.requests,
        sessions: activeAgentData.sessions,
        devices: activeAgentData.devices,
        workbenchTitles: activeAgentData.workbenchTitles,
        approvals,
        bots,
        jobs,
        snoozes,
        now: currentNow,
      }),
    };
  }, [useLiveFeed, activeLive, activeAgentData, approvals, bots, jobs, snoozes, expiryTick]);

  // Schedule a single wake-up timer at the exact next snooze or request expiration (never polling every second).
  const nextExpiry = useMemo(
    () => (enabled ? nextWaitingExpiryAt({ snoozes, requests: effectiveRequests, approvals, now }) : null),
    [enabled, snoozes, effectiveRequests, approvals, now],
  );
  useEffect(() => {
    if (!enabled || nextExpiry === null) return;
    const delay = Math.min(Math.max(50, nextExpiry - Date.now() + 25), MAX_TIMEOUT_MS);
    const timer = window.setTimeout(() => {
      const currentNow = Date.now();
      const pruned = pruneWaitingSnoozes(snoozesRef.current, currentNow);
      if (Object.keys(pruned).length !== Object.keys(snoozesRef.current).length) {
        writeWaitingSnoozes(snoozeKeyRef.current, pruned, currentNow);
        snoozesRef.current = pruned;
        setSnoozes(pruned);
      }
      setExpiryTick((tick) => tick + 1);
    }, delay);
    return () => window.clearTimeout(timer);
  }, [enabled, nextExpiry]);

  const queueItemsRef = useRef(queue.items);
  queueItemsRef.current = queue.items;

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

  // Keep sheet item pinned; detect cross-device resolution while viewing.
  const liveSheetItem = useMemo(() => {
    if (!sheetOpen) return null;
    if (sheetPinnedId) {
      const exact = queue.items.find((entry) => entry.id === sheetPinnedId);
      if (exact) return exact;
    }
    return null;
  }, [sheetOpen, sheetPinnedId, queue.items]);

  // Whenever the open sheet switches to an Agent request that lacks its full CliRequestView on Bot tab, fetch snapshot on-demand.
  useEffect(() => {
    if (!sheetOpen || !liveSheetItem || useLiveFeed) return;
    if (liveSheetItem.side === "agent" && liveSheetItem.boardItem.requestId && !liveSheetItem.request) {
      void fetchSnapshotShared();
    }
  }, [sheetOpen, liveSheetItem, useLiveFeed, fetchSnapshotShared]);

  useEffect(() => {
    if (liveSheetItem) {
      lastSheetItemRef.current = liveSheetItem;
    }
  }, [liveSheetItem]);

  const closeSheet = useCallback(() => {
    clearElsewhereTimer();
    guidanceInFlightIdRef.current = null;
    guidanceUncertainItemRef.current = null;
    setSheetOpen(false);
    setSheetPinnedId(null);
    setSheetResolvedElsewhere(null);
    setSheetGuidanceFailed(null);
    lastSheetItemRef.current = null;
    const opener = openerRef.current;
    const wasTray = opener?.classList.contains("waiting-tray") ?? false;
    openerRef.current = null;
    window.requestAnimationFrame(() => {
      window.requestAnimationFrame(() => {
        if (opener && opener.isConnected) {
          opener.focus({ preventScroll: true });
        } else if (wasTray) {
          document.querySelector<HTMLElement>(".waiting-tray")?.focus({ preventScroll: true });
        }
      });
    });
  }, [clearElsewhereTimer]);

  // When the pinned item disappears while the sheet is open:
  // - If discuss/skip guidance is in-flight or failed (unknown): hold sheet open on that item, never auto-advance.
  // - If a discuss/skip call had a network timeout/drop and the original request then closes: stay on sheet with uncertain-guidance notice.
  // - If handled locally: skip non-sheet items and advance to the next item that can be handled in-sheet (or close if none).
  // - If resolved elsewhere: show result for ~1s, then advance or close.
  useEffect(() => {
    if (!sheetOpen || !sheetPinnedId || liveSheetItem || sheetResolvedElsewhere || sheetGuidanceFailed) return;
    if (guidanceInFlightIdRef.current === sheetPinnedId) return;

    if (guidanceUncertainItemRef.current?.id === sheetPinnedId) {
      const uncertain = guidanceUncertainItemRef.current;
      guidanceUncertainItemRef.current = null;
      setSheetGuidanceFailed(uncertain);
      return;
    }

    const wasLocal = locallyHandledIdsRef.current.has(sheetPinnedId);
    if (wasLocal) {
      locallyHandledIdsRef.current.delete(sheetPinnedId);
      const next = nextAutoAdvanceSheetItem(queue.items);
      if (next) {
        setSheetPinnedId(next.id);
      } else {
        closeSheet();
      }
      return;
    }

    const vanished = lastSheetItemRef.current;
    if (vanished && vanished.id === sheetPinnedId) {
      setSheetResolvedElsewhere(vanished);
      clearElsewhereTimer();
      elsewhereTimerRef.current = window.setTimeout(() => {
        elsewhereTimerRef.current = undefined;
        setSheetResolvedElsewhere(null);
        lastSheetItemRef.current = null;
        const next = nextAutoAdvanceSheetItem(queueItemsRef.current);
        if (next) {
          setSheetPinnedId(next.id);
        } else {
          closeSheet();
        }
      }, 1_000);
      return;
    }

    const next = nextAutoAdvanceSheetItem(queue.items);
    if (next) setSheetPinnedId(next.id);
    else closeSheet();
  }, [sheetOpen, sheetPinnedId, liveSheetItem, sheetResolvedElsewhere, sheetGuidanceFailed, queue.items, closeSheet, clearElsewhereTimer]);

  const openSheet = useCallback((item?: WaitingQueueItem, opener?: HTMLElement | null) => {
    const target = item ?? trayItem ?? nextAutoAdvanceSheetItem(queue.items) ?? null;
    if (!target) return;
    if (opener !== undefined) openerRef.current = opener;
    else if (document.activeElement instanceof HTMLElement) openerRef.current = document.activeElement;

    clearElsewhereTimer();
    guidanceInFlightIdRef.current = null;
    guidanceUncertainItemRef.current = null;
    setSheetResolvedElsewhere(null);
    setSheetGuidanceFailed(null);
    lastSheetItemRef.current = target;
    setSheetPinnedId(target.id);
    setSheetOpen(true);

    // Fetch full request detail on-demand only if missing and not already on live WS feed.
    if (!useLiveFeed && target.side === "agent" && target.boardItem.requestId && !target.request) {
      void fetchSnapshotShared();
    }
  }, [trayItem, queue.items, clearElsewhereTimer, useLiveFeed, fetchSnapshotShared]);

  const openBoardItem = useCallback((boardItem: CliBoardWaitingItem, request: CliRequestView | undefined, opener?: HTMLElement | null) => {
    if (opener !== undefined) openerRef.current = opener;
    else if (document.activeElement instanceof HTMLElement) openerRef.current = document.activeElement;

    if (!useLiveFeed) {
      setAgentData((prev) => {
        const base = prev.scope === scopeRef.current ? prev : emptyAgentData(scopeRef.current);
        const hasBoard = base.boardWaiting.some((entry) => entry.id === boardItem.id);
        const hasReq = !request || base.requests.some((entry) => entry.id === request.id);
        if (hasBoard && hasReq) return base;
        const next: AgentWaitingData = {
          ...base,
          boardWaiting: hasBoard ? base.boardWaiting : [...base.boardWaiting, boardItem],
          requests: hasReq || !request ? base.requests : [...base.requests, request],
        };
        agentDataRef.current = next;
        return next;
      });
    }

    clearElsewhereTimer();
    guidanceInFlightIdRef.current = null;
    guidanceUncertainItemRef.current = null;
    setSheetResolvedElsewhere(null);
    setSheetGuidanceFailed(null);
    setSheetPinnedId(boardItem.id);
    setSheetOpen(true);

    if (!useLiveFeed && boardItem.requestId && !request && !agentDataRef.current.requests.some((r) => r.id === boardItem.requestId)) {
      void fetchSnapshotShared();
    }
  }, [clearElsewhereTimer, useLiveFeed, fetchSnapshotShared]);

  const openRequestItem = useCallback((request: CliRequestView, opener?: HTMLElement | null) => {
    const id = `request:${request.id}`;
    const existing = queueItemsRef.current.find((entry) => entry.id === id);
    if (existing) {
      openSheet(existing, opener);
      return;
    }
    const boardItem: CliBoardWaitingItem = {
      id,
      sessionKey: request.key,
      sessionTitle: request.tool || "Agent 会话",
      kind: "request",
      text: request.summary || request.tool || "等待审批",
      since: request.createdAt,
      requestId: request.id,
      requestKind: request.kind,
      ...(request.tool ? { tool: request.tool } : {}),
    };
    openBoardItem(boardItem, request, opener);
  }, [openSheet, openBoardItem]);

  const beginGuidanceAction = useCallback((itemId: string) => {
    guidanceInFlightIdRef.current = itemId;
    guidanceUncertainItemRef.current = null;
  }, []);

  const failGuidanceAction = useCallback((item: WaitingQueueItem) => {
    guidanceInFlightIdRef.current = null;
    guidanceUncertainItemRef.current = null;
    setSheetGuidanceFailed(item);
  }, []);

  const noteGuidanceUncertain = useCallback((item: WaitingQueueItem): boolean => {
    guidanceInFlightIdRef.current = null;
    const stillOpen = queueItemsRef.current.some((entry) => entry.id === item.id);
    if (!stillOpen) {
      guidanceUncertainItemRef.current = null;
      setSheetGuidanceFailed(item);
      return true;
    }
    guidanceUncertainItemRef.current = item;
    return false;
  }, []);

  const endGuidanceAction = useCallback((itemId: string) => {
    if (guidanceInFlightIdRef.current === itemId) {
      guidanceInFlightIdRef.current = null;
    }
    if (guidanceUncertainItemRef.current?.id === itemId) {
      guidanceUncertainItemRef.current = null;
    }
  }, []);

  const snoozeItem = useCallback((item: WaitingQueueItem) => {
    const currentNow = Date.now();
    locallyHandledIdsRef.current.add(item.id);
    const nextMap = snoozeQueueItem(snoozesRef.current, item, currentNow);
    writeWaitingSnoozes(snoozeKeyRef.current, nextMap, currentNow);
    snoozesRef.current = nextMap;
    setSnoozes(nextMap);
    window.dispatchEvent(new Event(WAITING_SNOOZE_EVENT));

    const remaining = queue.items.filter((entry) => entry.id !== item.id);
    if (remaining.length === 0) {
      showTransientNotice({ kind: "later", count: queue.snoozedCount + 1 });
    }
  }, [queue.items, queue.snoozedCount, showTransientNotice]);

  const restoreAllSnoozed = useCallback(() => {
    writeWaitingSnoozes(snoozeKeyRef.current, {}, Date.now());
    snoozesRef.current = {};
    setSnoozes({});
    showTransientNotice(null);
    window.dispatchEvent(new Event(WAITING_SNOOZE_EVENT));
  }, [showTransientNotice]);

  const markResolvedLocally = useCallback((item: WaitingQueueItem) => {
    locallyHandledIdsRef.current.add(item.id);
    const remaining = queue.items.filter((entry) => entry.id !== item.id);
    if (item.side === "agent") {
      if (!useLiveFeed) {
        setAgentData((prev) => ({
          ...prev,
          boardWaiting: prev.boardWaiting.filter((entry) => entry.id !== item.id),
          requests: item.boardItem.requestId
            ? prev.requests.filter((req) => req.id !== item.boardItem.requestId)
            : prev.requests,
        }));
      }
      // Notify an open TaskBoard to refresh once; useWaitingQueue itself does not listen to this event.
      window.dispatchEvent(new Event(WAITING_CLI_SYNC_EVENT));
    }
    if (remaining.length === 0) {
      showTransientNotice({ kind: "done" });
    }
  }, [queue.items, useLiveFeed, showTransientNotice]);

  return {
    items: queue.items,
    truncated: queue.truncated,
    snoozedCount: queue.snoozedCount,
    trayItem,
    sheetOpen,
    sheetItem: liveSheetItem,
    sheetItemResolvedElsewhere: sheetResolvedElsewhere,
    sheetGuidanceFailedItem: sheetGuidanceFailed,
    snapshotLoading: !useLiveFeed && snapshotLoading,
    snapshotFailed: !useLiveFeed && activeAgentData.snapshotFailed,
    transientNotice,
    openSheet,
    openBoardItem,
    openRequestItem,
    closeSheet,
    snoozeItem,
    restoreAllSnoozed,
    markResolvedLocally,
    beginGuidanceAction,
    failGuidanceAction,
    noteGuidanceUncertain,
    endGuidanceAction,
    refreshBoardForNotification,
  };
}
