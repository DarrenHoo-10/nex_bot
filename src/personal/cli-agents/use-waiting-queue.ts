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
  readWaitingSnoozes,
  waitingSnoozeStorageKey,
  writeWaitingSnoozes,
  type WaitingSnoozeMap,
} from "./board";
import {
  buildWaitingQueue,
  nextAutoAdvanceSheetItem,
  resolvePinnedWaitingId,
  shouldFetchAgentWaiting,
  snoozeQueueItem,
  type WaitingQueueItem,
} from "./waiting-queue";

/** Fired across components in the same tab whenever the snooze map changes. */
export const WAITING_SNOOZE_EVENT = "nex-waiting-snooze-change";
/** Fired by CliAgentsWorkspace when live requests/attention change while mounted. */
export const WAITING_CLI_SYNC_EVENT = "nex-cli-waiting-sync";

const LATER_NOTICE_MS = 6_000;
const DONE_NOTICE_MS = 1_800;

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
  snapshotLoading: boolean;
  snapshotFailed: boolean;
  transientNotice: WaitingTransientNotice;
  openSheet(item?: WaitingQueueItem, opener?: HTMLElement | null): void;
  openBoardItem(boardItem: CliBoardWaitingItem, request: CliRequestView | undefined, opener?: HTMLElement | null): void;
  closeSheet(): void;
  snoozeItem(item: WaitingQueueItem): void;
  restoreAllSnoozed(): void;
  markResolvedLocally(item: WaitingQueueItem): void;
  refreshAgent(options?: { timeoutMs?: number; force?: boolean }): Promise<WaitingQueueItem[]>;
}

export function useWaitingQueue({
  enabled,
  scope,
  agentSection,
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
  const [transientNotice, setTransientNotice] = useState<WaitingTransientNotice>(null);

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

  const openerRef = useRef<HTMLElement | null>(null);
  const inFlightRef = useRef<AbortController | null>(null);
  const noticeTimerRef = useRef<number | undefined>(undefined);
  const elsewhereTimerRef = useRef<number | undefined>(undefined);
  const locallyHandledIdsRef = useRef(new Set<string>());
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
    inFlightRef.current?.abort();
    inFlightRef.current = null;
    clearNoticeTimer();
    clearElsewhereTimer();
    locallyHandledIdsRef.current.clear();
    lastSheetItemRef.current = null;
    setAgentData(emptyAgentData(scope));
    setSnapshotLoading(false);
    setTrayPinnedId(null);
    setSheetOpen(false);
    setSheetPinnedId(null);
    setSheetResolvedElsewhere(null);
    setTransientNotice(null);
    setSnoozes(readWaitingSnoozes(waitingSnoozeStorageKey(scope), Date.now()));
  }, [scope, clearNoticeTimer, clearElsewhereTimer]);

  useEffect(() => () => {
    inFlightRef.current?.abort();
    clearNoticeTimer();
    clearElsewhereTimer();
  }, [clearNoticeTimer, clearElsewhereTimer]);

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

  const refreshAgent = useCallback(async (options?: { timeoutMs?: number; force?: boolean }): Promise<WaitingQueueItem[]> => {
    const currentScope = scopeRef.current;
    if (!agentSection) {
      return buildWaitingQueue({
        approvals: approvalsRef.current,
        bots: botsRef.current,
        jobs: jobsRef.current,
        snoozes: snoozesRef.current,
        now: Date.now(),
      }).items;
    }

    inFlightRef.current?.abort();
    const controller = new AbortController();
    inFlightRef.current = controller;
    let timeoutId: number | undefined;
    if (options?.timeoutMs && options.timeoutMs > 0) {
      timeoutId = window.setTimeout(() => controller.abort(), options.timeoutMs);
    }
    setSnapshotLoading(true);
    try {
      const [boardResult, snapshotResult] = await Promise.allSettled([
        fetchBoard(controller.signal),
        fetchSnapshot(controller.signal),
      ]);
      if (controller.signal.aborted || scopeRef.current !== currentScope) {
        return [];
      }
      const prev = agentDataRef.current.scope === currentScope
        ? agentDataRef.current
        : emptyAgentData(currentScope);

      // Rule: network failure or non-array waiting payload must keep previous data, never clear to 0.
      const nextBoardWaiting = boardResult.status === "fulfilled" && Array.isArray(boardResult.value.waiting)
        ? boardResult.value.waiting
        : prev.boardWaiting;

      let nextRequests = prev.requests;
      let nextSessions = prev.sessions;
      let nextDevices = prev.devices;
      let nextWorkbenchTitles = prev.workbenchTitles;
      let snapshotLoaded = prev.snapshotLoaded;
      let snapshotFailed = prev.snapshotFailed;

      if (snapshotResult.status === "fulfilled") {
        const snap = snapshotResult.value;
        nextRequests = snap.requests;
        nextSessions = snap.sessions;
        nextDevices = snap.devices;
        const titles = new Map<CliSessionKey, string>();
        for (const wb of snap.workbench) {
          if (wb.sessionKey && wb.title.trim()) titles.set(wb.sessionKey, wb.title.trim());
        }
        nextWorkbenchTitles = titles;
        snapshotLoaded = true;
        snapshotFailed = false;
      } else if (!prev.snapshotLoaded) {
        snapshotFailed = true;
      }

      const nextData: AgentWaitingData = {
        scope: currentScope,
        boardWaiting: nextBoardWaiting,
        requests: nextRequests,
        sessions: nextSessions,
        devices: nextDevices,
        workbenchTitles: nextWorkbenchTitles,
        boardLoaded: true,
        snapshotLoaded,
        snapshotFailed,
      };
      agentDataRef.current = nextData;
      setAgentData(nextData);

      return buildWaitingQueue({
        boardWaiting: nextData.boardWaiting,
        requests: nextData.requests,
        sessions: nextData.sessions,
        devices: nextData.devices,
        workbenchTitles: nextData.workbenchTitles,
        approvals: approvalsRef.current,
        bots: botsRef.current,
        jobs: jobsRef.current,
        snoozes: snoozesRef.current,
        now: Date.now(),
      }).items;
    } finally {
      if (timeoutId !== undefined) window.clearTimeout(timeoutId);
      if (inFlightRef.current === controller) {
        inFlightRef.current = null;
        setSnapshotLoading(false);
      }
    }
  }, [agentSection]);

  const wantAgent = enabled && agentSection && shouldFetchAgentWaiting(cliAgents);
  const agentCountKey = wantAgent ? `${cliAgents?.needsYou ?? 0}:${cliAgents?.waiting ?? 0}` : "0:0";

  // Fetch on-demand only when needsYou > 0 or waiting > 0; clear when Core explicitly reports 0.
  useEffect(() => {
    if (!enabled || !agentSection) return;
    if (!wantAgent) {
      inFlightRef.current?.abort();
      inFlightRef.current = null;
      setSnapshotLoading(false);
      setAgentData((prev) => (prev.boardWaiting.length || prev.requests.length
        ? { ...prev, boardWaiting: [], requests: [] }
        : prev));
      return;
    }
    void refreshAgent();
  }, [enabled, agentSection, wantAgent, agentCountKey, scope, refreshAgent]);

  // Refetch on returning to foreground (only when wantAgent is true) or when CliAgentsWorkspace signals a live change.
  useEffect(() => {
    if (!enabled || !agentSection) return;
    const onVisible = () => {
      if (document.visibilityState === "visible" && wantAgent) {
        void refreshAgent();
      }
    };
    const onCliSync = () => {
      if (wantAgent || agentDataRef.current.boardWaiting.length > 0) {
        void refreshAgent();
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener(WAITING_CLI_SYNC_EVENT, onCliSync);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener(WAITING_CLI_SYNC_EVENT, onCliSync);
    };
  }, [enabled, agentSection, wantAgent, refreshAgent]);

  const activeAgentData = agentData.scope === scope ? agentData : emptyAgentData(scope);

  const queue = useMemo(() => buildWaitingQueue({
    boardWaiting: activeAgentData.boardWaiting,
    requests: activeAgentData.requests,
    sessions: activeAgentData.sessions,
    devices: activeAgentData.devices,
    workbenchTitles: activeAgentData.workbenchTitles,
    approvals,
    bots,
    jobs,
    snoozes,
    now: Date.now(),
  }), [activeAgentData, approvals, bots, jobs, snoozes]);
  const queueItemsRef = useRef(queue.items);
  queueItemsRef.current = queue.items;

  // Keep tray item pinned until resolved/snoozed.
  // Do not lock onto a Bot approval before the initial Agent fetch settles, so the true oldest item wins.
  const waitingInitialAgent = wantAgent && !activeAgentData.boardLoaded;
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

  useEffect(() => {
    if (liveSheetItem) {
      lastSheetItemRef.current = liveSheetItem;
    }
  }, [liveSheetItem]);

  const closeSheet = useCallback(() => {
    clearElsewhereTimer();
    setSheetOpen(false);
    setSheetPinnedId(null);
    setSheetResolvedElsewhere(null);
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
  // - If we handled it locally: advance only if the next queued item can be handled in-sheet
  //   (never auto-jump or skip past secret/decide/error; close so the tray surfaces it).
  // - If resolved elsewhere: show result for ~1s, then advance or close.
  useEffect(() => {
    if (!sheetOpen || !sheetPinnedId || liveSheetItem || sheetResolvedElsewhere) return;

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
  }, [sheetOpen, sheetPinnedId, liveSheetItem, sheetResolvedElsewhere, queue.items, closeSheet, clearElsewhereTimer]);

  const openSheet = useCallback((item?: WaitingQueueItem, opener?: HTMLElement | null) => {
    const target = item ?? trayItem ?? queue.items.find((entry) => entry.canHandleInSheet) ?? null;
    if (!target) return;
    if (opener !== undefined) openerRef.current = opener;
    else if (document.activeElement instanceof HTMLElement) openerRef.current = document.activeElement;

    clearElsewhereTimer();
    setSheetResolvedElsewhere(null);
    lastSheetItemRef.current = target;
    setSheetPinnedId(target.id);
    setSheetOpen(true);

    // Ensure full request detail is fetched if an Agent request lacks its CliRequestView.
    if (target.side === "agent" && target.boardItem.requestId && !target.request) {
      void refreshAgent({ force: true });
    }
  }, [trayItem, queue.items, clearElsewhereTimer, refreshAgent]);

  const openBoardItem = useCallback((boardItem: CliBoardWaitingItem, request: CliRequestView | undefined, opener?: HTMLElement | null) => {
    if (opener !== undefined) openerRef.current = opener;
    else if (document.activeElement instanceof HTMLElement) openerRef.current = document.activeElement;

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

    clearElsewhereTimer();
    setSheetResolvedElsewhere(null);
    setSheetPinnedId(boardItem.id);
    setSheetOpen(true);

    if (boardItem.requestId && !request && !agentDataRef.current.requests.some((r) => r.id === boardItem.requestId)) {
      void refreshAgent({ force: true });
    }
  }, [clearElsewhereTimer, refreshAgent]);

  const snoozeItem = useCallback((item: WaitingQueueItem) => {
    const now = Date.now();
    locallyHandledIdsRef.current.add(item.id);
    const nextMap = snoozeQueueItem(snoozesRef.current, item, now);
    writeWaitingSnoozes(snoozeKeyRef.current, nextMap, now);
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
      setAgentData((prev) => ({
        ...prev,
        boardWaiting: prev.boardWaiting.filter((entry) => entry.id !== item.id),
        requests: item.boardItem.requestId
          ? prev.requests.filter((req) => req.id !== item.boardItem.requestId)
          : prev.requests,
      }));
      window.dispatchEvent(new Event(WAITING_CLI_SYNC_EVENT));
      void refreshAgent({ force: true });
    }
    if (remaining.length === 0) {
      showTransientNotice({ kind: "done" });
    }
  }, [queue.items, refreshAgent, showTransientNotice]);

  return {
    items: queue.items,
    truncated: queue.truncated,
    snoozedCount: queue.snoozedCount,
    trayItem,
    sheetOpen,
    sheetItem: liveSheetItem,
    sheetItemResolvedElsewhere: sheetResolvedElsewhere,
    snapshotLoading,
    snapshotFailed: activeAgentData.snapshotFailed,
    transientNotice,
    openSheet,
    openBoardItem,
    closeSheet,
    snoozeItem,
    restoreAllSnoozed,
    markResolvedLocally,
    refreshAgent,
  };
}
