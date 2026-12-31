// Native group status board: desktop right drawer and mobile bottom sheet.
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Check, ExternalLink, Hash, MessageSquare, Pencil, Plus, RefreshCw, Trash2, X } from "lucide-react";
import { userErrorText } from "../lib/http-errors";
import type { LocaleKey } from "../locales";
import { desktop, type RecordRow } from "./api";
import { addBackStep } from "./android-back";
import { useSheetSwipeDown } from "./cli-agents/RequestCard";
import { usePhoneWidth } from "./cli-agents/use-phone-width";
import {
  actorDisplayName,
  applyBoardChanges,
  boardErrorText,
  charCount,
  errorStatus,
  formatBoardTime,
  formatLeaseRemaining,
  formatWorkTitle,
  GROUP_BOARD_KINDS,
  GROUP_BOARD_SUMMARY_MAX,
  GROUP_WORK_STATUSES,
  GroupBoardUnsupportedError,
  isBoardConflictError,
  isBoardNotFoundError,
  isBoardUnsupportedError,
  isEntryActive,
  isWorkUpdateStatus,
  loadBoardPage,
  refDisplayLabel,
  safeExternalUrl,
  updateGroupWork,
  writeGroupBoard,
  type GroupBoardEntry,
  type GroupBoardKind,
  type GroupBoardListResponse,
  type GroupBoardRef,
  type GroupBoardResolveStatus,
  type GroupBoardScope,
  type GroupBoardStatus,
  type GroupBoardWork,
  type GroupBoardWriteRequest,
  type GroupWorkStatus,
} from "./group-board";
import { boardText } from "./group-board-i18n";
import { useModalFocus } from "./ui/modal-layer";
import { Select, type SelectOption } from "./ui/Select";
import { PRIVACY_CHANGE } from "./workspace-sync";

export interface GroupBoardPanelProps {
  groupId: string;
  groupName?: string;
  archived: boolean;
  bots: RecordRow[];
  initial: string;
  /** Bumps when this group's privacy epoch, messages, deliveries, or collaborations change. */
  revision: string;
  /** A new message or delivery can change work state without changing a board cursor. */
  conversationRevision?: string;
  /** Faster background poll while group members or collaborations are actively working. */
  active?: boolean;
  opener?: HTMLElement | null;
  onJumpMessage?(messageId: string): void;
  onContinueWork(work: GroupBoardWork): void;
  close(): void;
}

const REACTIVE_DEBOUNCE_MS = 350;
const MIN_REACTIVE_GAP_MS = 1500;
const POLL_ACTIVE_MS = 5000;
const POLL_IDLE_MS = 12_000;
const NEAR_LIMIT = GROUP_BOARD_SUMMARY_MAX - 40;

const KIND_KEY: Record<GroupBoardKind, LocaleKey> = {
  task: "groupBoard.kind.task",
  decision: "groupBoard.kind.decision",
  finding: "groupBoard.kind.finding",
  blocker: "groupBoard.kind.blocker",
};

const STATUS_KEY: Record<GroupBoardStatus, LocaleKey> = {
  open: "groupBoard.status.open",
  claimed: "groupBoard.status.claimed",
  done: "groupBoard.status.done",
  dismissed: "groupBoard.status.dismissed",
  superseded: "groupBoard.status.superseded",
};

const WORK_STATUS_KEY: Record<GroupWorkStatus, LocaleKey> = {
  active: "groupBoard.work.active",
  waiting: "groupBoard.work.waiting",
  completed: "groupBoard.work.completed",
  archived: "groupBoard.work.archived",
  idle: "groupBoard.work.idle",
};

/** Shared lightweight form for both creating and inline editing a board summary. */
function BoardSummaryForm({
  className,
  value,
  busy,
  stale = false,
  submitLabel,
  busyLabel,
  placeholder,
  header,
  onChange,
  onCancel,
  onSubmit,
}: {
  className: string;
  value: string;
  busy: boolean;
  stale?: boolean;
  submitLabel: string;
  busyLabel: string;
  placeholder?: string;
  header?: ReactNode;
  onChange(value: string): void;
  onCancel(): void;
  onSubmit(): void;
}) {
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const imeEndedAt = useRef(0);
  const count = charCount(value);
  const over = charCount(value.trim()) > GROUP_BOARD_SUMMARY_MAX;

  useEffect(() => {
    const frame = window.requestAnimationFrame(() => {
      const el = inputRef.current;
      if (!el) return;
      el.focus({ preventScroll: true });
      el.setSelectionRange(el.value.length, el.value.length);
    });
    return () => window.cancelAnimationFrame(frame);
  }, []);

  return (
    <form
      className={className}
      onSubmit={(event: FormEvent) => {
        event.preventDefault();
        onSubmit();
      }}
    >
      {header}
      <textarea
        ref={inputRef}
        rows={2}
        maxLength={GROUP_BOARD_SUMMARY_MAX * 2}
        value={value}
        disabled={busy}
        aria-label={boardText("groupBoard.summaryLabel")}
        placeholder={placeholder}
        onChange={(event) => onChange(event.target.value)}
        onCompositionEnd={() => { imeEndedAt.current = Date.now(); }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150) return;
          if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
            event.preventDefault();
            onSubmit();
          }
        }}
      />
      <div className="group-board-form-foot">
        <small className={`group-board-char-count${over ? " is-over" : count >= NEAR_LIMIT ? " is-near" : ""}`}>
          {count}/{GROUP_BOARD_SUMMARY_MAX}
        </small>
        <div className="group-board-form-actions">
          <button type="button" className="group-board-btn" disabled={busy} onClick={onCancel}>
            {boardText("groupBoard.cancel")}
          </button>
          <button type="submit" className="group-board-btn is-primary" disabled={busy || stale || !value.trim() || over}>
            {busy ? busyLabel : submitLabel}
          </button>
        </div>
      </div>
    </form>
  );
}

export function GroupBoardPanel({
  groupId,
  groupName,
  archived,
  bots,
  initial,
  revision,
  conversationRevision,
  active = false,
  opener,
  onJumpMessage,
  onContinueWork,
  close,
}: GroupBoardPanelProps) {
  const phone = usePhoneWidth();
  const [workId, setWorkId] = useState("");
  const [includeClosed, setIncludeClosed] = useState(false);

  const [snapshot, setSnapshot] = useState<{ scopeKey: string; queryKey: string; data: GroupBoardListResponse }>();
  const [works, setWorks] = useState<GroupBoardWork[]>([]);
  const [workBusy, setWorkBusy] = useState(false);
  const workOp = useRef<{ workId: string; status: string; clientId: string } | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [unsupported, setUnsupported] = useState(false);
  const [loadError, setLoadError] = useState("");
  const [missingWork, setMissingWork] = useState(false);
  const [actionError, setActionError] = useState("");

  const [creating, setCreating] = useState(false);
  const [createKind, setCreateKind] = useState<GroupBoardKind>("task");
  const [createSummary, setCreateSummary] = useState("");
  const [createBusy, setCreateBusy] = useState(false);

  const [editing, setEditing] = useState<{ id: string; baseVersion: number; summary: string } | null>(null);
  const [busyEntryId, setBusyEntryId] = useState("");
  const [confirmDeleteId, setConfirmDeleteId] = useState("");
  const [highlightedId, setHighlightedId] = useState("");
  const [now, setNow] = useState(Date.now);

  const sheetRef = useRef<HTMLElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const hasLoadedRef = useRef(false);
  const opKeyRef = useRef<{ digest: string; key: string } | null>(null);
  const pendingJump = useRef<string | null>(null);
  const requestLoadRef = useRef<(mode: "explicit" | "reactive") => void>(() => {});
  const lastSigRef = useRef<{ queryKey: string; sig: string }>({ queryKey: "", sig: "" });
  const unsupportedRef = useRef(unsupported);
  unsupportedRef.current = unsupported;
  const activeRef = useRef(active);
  activeRef.current = active;
  const conversationRef = useRef(conversationRevision);
  conversationRef.current = conversationRevision;
  const returnFocusRef = useRef<HTMLElement | null>(
    opener ?? (typeof document !== "undefined" && document.activeElement instanceof HTMLElement ? document.activeElement : null),
  );
  if (opener && opener !== returnFocusRef.current) returnFocusRef.current = opener;

  const scope: GroupBoardScope = workId ? "work" : "group";
  const scopeKey = workId ? `work:${workId}` : "group";
  const queryKey = JSON.stringify([groupId, scope, workId, includeClosed]);
  const panelAria = groupName ? boardText("groupBoard.panelAria", { name: groupName }) : boardText("groupBoard.groupScope");

  const swipe = useSheetSwipeDown(phone ? close : undefined);
  useModalFocus(phone, sheetRef);

  useLayoutEffect(() => () => {
    const target = returnFocusRef.current;
    if (!target) return;
    const activeEl = document.activeElement;
    const host = sheetRef.current ?? bodyRef.current?.closest(".group-board-panel") ?? null;
    if ((!host || !activeEl || !host.contains(activeEl)) && activeEl && activeEl !== document.body && activeEl !== document.documentElement) return;
    window.requestAnimationFrame(() => {
      const nowActive = document.activeElement;
      if ((!nowActive || nowActive === document.body || nowActive === document.documentElement) && target.isConnected) {
        target.focus({ preventScroll: true });
      }
    });
  }, []);

  useEffect(() => (phone ? addBackStep(() => { close(); return true; }) : undefined), [phone, close]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing || event.defaultPrevented) return;
      const target = event.target as HTMLElement | null;
      if (!phone && target?.closest?.("input, textarea") && !target.closest(".group-board-panel")) return;
      event.preventDefault();
      if (editing) setEditing(null);
      else if (creating) setCreating(false);
      else if (confirmDeleteId) setConfirmDeleteId("");
      else close();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [close, phone, editing, creating, confirmDeleteId]);

  useEffect(() => {
    const timer = window.setInterval(() => { if (!document.hidden) setNow(Date.now()); }, 30_000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    if (!highlightedId) return;
    const timer = window.setTimeout(() => setHighlightedId(""), 1600);
    return () => window.clearTimeout(timer);
  }, [highlightedId]);

  useEffect(() => {
    setEditing(null);
    setCreating(false);
    setCreateSummary("");
    opKeyRef.current = null;
    workOp.current = null;
    pendingJump.current = null;
    setConfirmDeleteId("");
    setActionError("");
    setMissingWork(false);
  }, [scopeKey]);

  // Single-in-flight coalesced loader with debounce + cooldown so bursts never hammer Core.
  useEffect(() => {
    let closed = false;
    let current: AbortController | undefined;
    let queued: "explicit" | "reactive" | undefined;
    let debounceTimer: number | undefined;
    let pollTimer: number | undefined;
    let lastFinishedAt = 0;
    let base: GroupBoardListResponse | undefined;
    let lastFull = 0;
    let lastConversation: string | undefined;

    const schedulePoll = () => {
      window.clearTimeout(pollTimer);
      if (closed || document.hidden || unsupportedRef.current) return;
      pollTimer = window.setTimeout(() => run("reactive"), activeRef.current ? POLL_ACTIVE_MS : POLL_IDLE_MS);
    };

    const run = (mode: "explicit" | "reactive") => {
      if (closed) return;
      if (mode === "reactive" && (document.hidden || unsupportedRef.current)) return;
      window.clearTimeout(debounceTimer);
      debounceTimer = undefined;
      window.clearTimeout(pollTimer);
      if (current) {
        queued = mode === "explicit" || queued === "explicit" ? "explicit" : "reactive";
        return;
      }
      const controller = new AbortController();
      current = controller;
      setRefreshing(true);
      if (lastSigRef.current.queryKey !== queryKey) setLoading(true);

      // Refresh the picker when this group changes. Unrelated workspace
      // revisions and ordinary polls can keep using the board cursor.
      const conversation = conversationRef.current;
      const previous = mode === "reactive" && conversation === lastConversation && Date.now() - lastFull < 60_000
        ? base : undefined;
      void loadBoardPage(
        { groupId, scope, ...(workId ? { workId } : {}), includeClosed, afterSeq: previous?.boardSeq },
        controller.signal,
      )
        .then((page) => {
          if (closed || controller.signal.aborted) return;
          if (!previous || page.works) {
            lastFull = Date.now();
            lastConversation = conversation;
          }
          const data = applyBoardChanges(previous, page);
          base = data;
          hasLoadedRef.current = true;
          const sig = JSON.stringify(data);
          if (lastSigRef.current.queryKey !== queryKey || lastSigRef.current.sig !== sig) {
            lastSigRef.current = { queryKey, sig };
            setSnapshot({ scopeKey, queryKey, data });
          }
          if (page.works) setWorks(page.works);
          setUnsupported(false);
          setLoadError("");
          setMissingWork(false);
          setLoading(false);
        })
        .catch((failure: unknown) => {
          if (closed || controller.signal.aborted) return;
          setLoading(false);
          if ([401, 403, 404].includes(errorStatus(failure) ?? 0)) {
            base = undefined;
            lastSigRef.current = { queryKey: "", sig: "" };
            setSnapshot(undefined);
            setWorks([]);
            setCreating(false);
            setCreateSummary("");
            setEditing(null);
            opKeyRef.current = null;
          }
          if (isBoardUnsupportedError(failure, scope) && (!workId || !hasLoadedRef.current)) {
            setUnsupported(true);
            setLoadError("");
            setMissingWork(false);
            return;
          }
          const lostWork = Boolean(workId && isBoardNotFoundError(failure));
          setMissingWork(lostWork);
          setLoadError(boardErrorText(failure, boardText("groupBoard.loadFailed"), scope));
        })
        .finally(() => {
          current = undefined;
          lastFinishedAt = Date.now();
          if (!closed) setRefreshing(false);
          if (closed) return;
          if (queued) {
            const next = queued;
            queued = undefined;
            request(next);
          } else {
            schedulePoll();
          }
        });
    };

    const request = (mode: "explicit" | "reactive") => {
      if (closed) return;
      if (mode === "explicit") {
        run("explicit");
        return;
      }
      if (document.hidden || unsupportedRef.current) return;
      if (current) {
        queued ??= "reactive";
        return;
      }
      const wait = Math.max(REACTIVE_DEBOUNCE_MS, lastFinishedAt + MIN_REACTIVE_GAP_MS - Date.now());
      if (debounceTimer === undefined) debounceTimer = window.setTimeout(() => run("reactive"), wait);
    };

    requestLoadRef.current = request;
    const onReactive = () => request("reactive");
    const onVisibility = () => {
      if (document.hidden) {
        window.clearTimeout(debounceTimer);
        debounceTimer = undefined;
        window.clearTimeout(pollTimer);
      } else {
        base = undefined;
        request("reactive");
      }
    };

    window.addEventListener("nex-group-change", onReactive);
    window.addEventListener(PRIVACY_CHANGE, onReactive);
    document.addEventListener("visibilitychange", onVisibility);
    run("explicit");

    return () => {
      closed = true;
      current?.abort();
      window.clearTimeout(debounceTimer);
      window.clearTimeout(pollTimer);
      window.removeEventListener("nex-group-change", onReactive);
      window.removeEventListener(PRIVACY_CHANGE, onReactive);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [groupId, scope, workId, includeClosed, scopeKey, queryKey]);

  const prevRevisionRef = useRef(revision);
  useEffect(() => {
    if (prevRevisionRef.current === revision) return;
    prevRevisionRef.current = revision;
    requestLoadRef.current("reactive");
  }, [revision]);

  const currentData = snapshot?.queryKey === queryKey ? snapshot.data : undefined;
  const entries = currentData?.entries ?? [];
  useEffect(() => {
    if (!currentData || !pendingJump.current) return;
    const id = pendingJump.current;
    pendingJump.current = null;
    const target = document.getElementById(`group-board-entry-${id}`);
    if (!target) {
      setActionError(boardText("groupBoard.notFoundRefreshed"));
      return;
    }
    target.scrollIntoView({ block: "center", behavior: "smooth" });
    setHighlightedId(id);
  }, [currentData]);

  useEffect(() => {
    if (confirmDeleteId && !entries.some((item) => item.id === confirmDeleteId)) setConfirmDeleteId("");
    if (editing) {
      const latest = entries.find((item) => item.id === editing.id);
      if (!latest || !isEntryActive(latest)) setEditing(null);
    }
  }, [entries, confirmDeleteId, editing]);

  const manualRefresh = useCallback(() => {
    setUnsupported(false);
    unsupportedRef.current = false;
    setActionError("");
    requestLoadRef.current("explicit");
  }, []);

  const runWrite = useCallback(
    async (
      payload: Omit<GroupBoardWriteRequest, "groupId" | "scope" | "workId" | "clientId">,
      options?: { entryId?: string; onSuccess?: () => void },
    ) => {
      const digest = JSON.stringify([groupId, scope, workId, payload]);
      if (opKeyRef.current?.digest !== digest) opKeyRef.current = { digest, key: crypto.randomUUID() };
      setActionError("");
      if (options?.entryId) setBusyEntryId(options.entryId);
      else setCreateBusy(true);

      try {
        await writeGroupBoard({
          groupId,
          scope,
          ...(workId ? { workId } : {}),
          clientId: opKeyRef.current.key,
          ...payload,
        });
        opKeyRef.current = null;
        options?.onSuccess?.();
        requestLoadRef.current("explicit");
      } catch (failure: unknown) {
        const status = errorStatus(failure);
        if (failure instanceof GroupBoardUnsupportedError || status === 405 || status === 501) {
          setUnsupported(true);
          setActionError("");
        } else if (status === 404 && (hasLoadedRef.current || payload.entryId)) {
          opKeyRef.current = null;
          setActionError(boardText("groupBoard.notFoundRefreshed"));
          requestLoadRef.current("explicit");
        } else if (isBoardConflictError(failure)) {
          opKeyRef.current = null;
          setActionError(boardErrorText(failure, boardText("groupBoard.conflictRefreshed"), scope));
          requestLoadRef.current("explicit");
        } else {
          setActionError(boardErrorText(failure, boardText("groupBoard.writeFailed"), scope));
        }
      } finally {
        if (options?.entryId) setBusyEntryId("");
        else setCreateBusy(false);
      }
    },
    [groupId, scope, workId],
  );

  const validateSummary = (raw: string): string | null => {
    const trimmed = raw.trim();
    if (!trimmed) {
      setActionError(boardText("groupBoard.summaryRequired"));
      return null;
    }
    if (charCount(trimmed) > GROUP_BOARD_SUMMARY_MAX) {
      setActionError(boardText("groupBoard.summaryTooLong", { max: GROUP_BOARD_SUMMARY_MAX }));
      return null;
    }
    return trimmed;
  };

  const submitCreate = () => {
    if (archived || createBusy) return;
    const summary = validateSummary(createSummary);
    if (!summary) return;
    void runWrite(
      { action: "post", kind: createKind, summary },
      { onSuccess: () => { setCreateSummary(""); setCreating(false); } },
    );
  };

  const submitEdit = (entry: GroupBoardEntry) => {
    if (!editing || editing.id !== entry.id || archived || busyEntryId || editing.baseVersion !== entry.version) return;
    const summary = validateSummary(editing.summary);
    if (!summary) return;
    if (summary === entry.summary.trim() && editing.baseVersion === entry.version) {
      setEditing(null);
      return;
    }
    void runWrite(
      { action: "update", entryId: entry.id, expectedVersion: editing.baseVersion, summary },
      { entryId: entry.id, onSuccess: () => setEditing(null) },
    );
  };

  const resolveEntry = (entry: GroupBoardEntry, status: GroupBoardResolveStatus) => {
    if (archived || busyEntryId) return;
    setConfirmDeleteId("");
    void runWrite({ action: "resolve", entryId: entry.id, expectedVersion: entry.version, status }, { entryId: entry.id });
  };

  const deleteEntry = (entry: GroupBoardEntry) => {
    if (archived || busyEntryId) return;
    void runWrite(
      { action: "delete", entryId: entry.id, expectedVersion: entry.version },
      {
        entryId: entry.id,
        onSuccess: () => {
          setConfirmDeleteId("");
          setEditing((cur) => (cur?.id === entry.id ? null : cur));
        },
      },
    );
  };

  const openRef = (ref: GroupBoardRef) => {
    if (ref.kind === "message") {
      onJumpMessage?.(ref.id);
      if (phone) close();
    } else if (ref.kind === "entry") {
      const target = document.getElementById(`group-board-entry-${ref.id}`);
      if (target) {
        target.scrollIntoView({ block: "center", behavior: "smooth" });
        setHighlightedId(ref.id);
      } else {
        pendingJump.current = ref.id;
        if (includeClosed) manualRefresh();
        else setIncludeClosed(true);
      }
    } else if (ref.kind === "url") {
      const safe = safeExternalUrl(ref.id);
      if (!safe) return;
      if (desktop?.openExternal) void desktop.openExternal(safe).catch(() => {});
      else window.open(safe, "_blank", "noopener,noreferrer");
    }
  };

  const scopeOptions = useMemo<SelectOption[]>(() => {
    const list: SelectOption[] = [{ value: "", label: boardText("groupBoard.groupScope") }];
    const seen = new Set<string>();
    for (const work of works) {
      if (seen.has(work.id)) continue;
      seen.add(work.id);
      const title = formatWorkTitle(work);
      list.push({ value: work.id, label: work.status && work.id !== workId
        ? `${boardText(WORK_STATUS_KEY[work.status])} · ${title}` : title });
    }
    if (workId && !seen.has(workId)) {
      list.push({ value: workId, label: boardText("groupBoard.workFallback", { id: workId.slice(0, 8) }) });
    }
    return list;
  }, [works, workId]);

  const selectedWork = works.find((item) => item.id === workId);
  const changeWorkStatus = async (status: string) => {
    if (archived || workBusy || !selectedWork?.status || !isWorkUpdateStatus(status)) return;
    if (workOp.current?.workId !== workId || workOp.current.status !== status) {
      workOp.current = { workId, status, clientId: crypto.randomUUID() };
    }
    setWorkBusy(true);
    setActionError("");
    try {
      await updateGroupWork({ groupId, workId, status, clientId: workOp.current.clientId });
      workOp.current = null;
      setWorks((list) => list.map((item) => item.id === workId ? { ...item, status } : item));
    } catch (failure) {
      if ([403, 404, 409].includes(errorStatus(failure) ?? 0)) workOp.current = null;
      setActionError(userErrorText(failure, boardText("groupBoard.work.updateFailed")));
    } finally {
      setWorkBusy(false);
      requestLoadRef.current("explicit");
    }
  };

  const activeCount = useMemo(() => entries.filter(isEntryActive).length, [entries]);

  const headerNode = (
    <div className="group-board-head">
      <div className="group-board-title">
        <strong>{boardText("groupBoard.title")}</strong>
        {!unsupported && currentData && activeCount > 0 ? <span className="group-board-count">{activeCount}</span> : null}
      </div>
      <div className="group-board-head-actions">
        {!archived && !unsupported && !missingWork ? (
          <button
            type="button"
            className={`group-board-add-btn${creating ? " is-active" : ""}`}
            aria-expanded={creating}
            onClick={() => { setActionError(""); setCreating((open) => !open); }}
          >
            <Plus size={14} aria-hidden="true" />
            <span>{boardText("groupBoard.add")}</span>
          </button>
        ) : null}
        <button
          type="button"
          className={`icon-button${refreshing ? " is-spinning" : ""}`}
          aria-label={boardText("groupBoard.refresh")}
          title={boardText("groupBoard.refresh")}
          disabled={refreshing}
          onClick={manualRefresh}
        >
          <RefreshCw size={15} aria-hidden="true" />
        </button>
        <button type="button" className="icon-button" aria-label={boardText("groupBoard.closePanel")} onClick={close}>
          <X size={17} aria-hidden="true" />
        </button>
      </div>
    </div>
  );

  const panelBody = (
    <>
      {!unsupported ? (
        <div className="group-board-controls">
          {scopeOptions.length > 1 ? (
            <Select
              className="group-board-scope-select"
              aria-label={boardText("groupBoard.scopeLabel")}
              options={scopeOptions}
              value={workId}
              disabled={workBusy || createBusy || Boolean(busyEntryId)}
              onChange={setWorkId}
            />
          ) : (
            <span className="group-board-scope-tag">{boardText("groupBoard.groupScope")}</span>
          )}
          <button
            type="button"
            className={`group-board-filter-chip${includeClosed ? " is-on" : ""}`}
            aria-pressed={includeClosed}
            disabled={workBusy || createBusy || Boolean(busyEntryId)}
            onClick={() => setIncludeClosed((value) => !value)}
          >
            {boardText("groupBoard.closed")}
          </button>
        </div>
      ) : null}
      {!unsupported && !missingWork && selectedWork?.status ? (
        <div className="group-board-controls">
          <Select
            className="group-board-scope-select"
            aria-label={boardText("groupBoard.work.status")}
            value={selectedWork.status}
            options={[
              ...(selectedWork.status === "idle" ? [{ value: "idle", label: boardText("groupBoard.work.idle"), disabled: true }] : []),
              ...GROUP_WORK_STATUSES.map((value) => ({ value, label: boardText(WORK_STATUS_KEY[value]) })),
            ]}
            disabled={archived || workBusy || !currentData}
            onChange={(status) => void changeWorkStatus(status)}
          />
          {!archived && (
            <button
              type="button"
              className="group-board-btn is-primary"
              disabled={workBusy || !currentData}
              onClick={() => { onContinueWork(selectedWork); if (phone) close(); }}
            >
              <MessageSquare size={14} aria-hidden="true" />
              {boardText("groupBoard.work.continue")}
            </button>
          )}
        </div>
      ) : null}
      {archived && !unsupported ? <p className="group-board-notice">{boardText("groupBoard.archived")}</p> : null}
      {actionError ? (
        <div className="group-board-error" role="alert">
          <span>{actionError}</span>
          <button type="button" className="icon-button" aria-label={boardText("groupBoard.dismissError")} onClick={() => setActionError("")}>
            <X size={14} aria-hidden="true" />
          </button>
        </div>
      ) : null}
      {loadError && currentData ? (
        <div className="group-board-error" role="alert">
          <span>{loadError}</span>
          <button type="button" className="group-board-link-btn" onClick={manualRefresh}>{boardText("groupBoard.retry")}</button>
        </div>
      ) : null}
      {creating && !archived && !unsupported && !missingWork ? (
        <BoardSummaryForm
          className="group-board-form"
          value={createSummary}
          busy={createBusy}
          submitLabel={boardText("groupBoard.create")}
          busyLabel={boardText("groupBoard.creating")}
          placeholder={boardText("groupBoard.summaryPlaceholder")}
          header={(
            <div className="group-board-kinds" role="radiogroup" aria-label={boardText("groupBoard.kindLabel")}>
              {GROUP_BOARD_KINDS.map((kind) => (
                <button
                  key={kind}
                  type="button"
                  role="radio"
                  aria-checked={createKind === kind}
                  className={`group-board-kind-chip${createKind === kind ? " is-on" : ""}`}
                  data-kind={kind}
                  disabled={createBusy}
                  onClick={() => setCreateKind(kind)}
                >
                  {boardText(KIND_KEY[kind])}
                </button>
              ))}
            </div>
          )}
          onChange={(value) => { setCreateSummary(value); if (actionError) setActionError(""); }}
          onCancel={() => setCreating(false)}
          onSubmit={submitCreate}
        />
      ) : null}
      <div className="group-board-body" ref={bodyRef} tabIndex={0} aria-label={panelAria}>
        {unsupported ? (
          <div className="group-board-empty" role="status">
            <p>{boardText("groupBoard.unsupported")}</p>
            <button type="button" className="group-board-btn" onClick={manualRefresh}>{boardText("groupBoard.retry")}</button>
          </div>
        ) : loadError && !currentData ? (
          <div className="group-board-empty is-error" role="alert">
            <p>{loadError}</p>
            <div className="group-board-empty-actions">
              {missingWork ? (
                <button type="button" className="group-board-btn is-primary" onClick={() => setWorkId("")}>
                  {boardText("groupBoard.backToGroup")}
                </button>
              ) : null}
              <button type="button" className="group-board-btn" onClick={manualRefresh}>{boardText("groupBoard.retry")}</button>
            </div>
          </div>
        ) : loading && !currentData ? (
          <p className="group-board-empty" role="status">{boardText("groupBoard.loading")}</p>
        ) : entries.length === 0 ? (
          <div className="group-board-empty" role="status">
            <p>{boardText(includeClosed ? "groupBoard.emptyAll" : workId ? "groupBoard.emptyWork" : "groupBoard.emptyActive")}</p>
            <div className="group-board-empty-actions">
              {!archived && !creating ? (
                <button type="button" className="group-board-btn is-primary" onClick={() => { setActionError(""); setCreating(true); }}>
                  {boardText("groupBoard.addEntry")}
                </button>
              ) : null}
              {!includeClosed ? (
                <button type="button" className="group-board-btn" onClick={() => setIncludeClosed(true)}>
                  {boardText("groupBoard.showClosed")}
                </button>
              ) : null}
            </div>
          </div>
        ) : (
          <div className="group-board-list" role="list">
            {entries.map((entry) => {
              const entryActive = isEntryActive(entry);
              const isEditing = editing?.id === entry.id;
              const isBusy = busyEntryId === entry.id;
              const assignee = entry.assigneeId ? actorDisplayName(entry.assigneeId, bots, initial) : null;
              const leaseText = entry.status === "claimed" ? formatLeaseRemaining(entry.leaseUntil, now) : null;

              return (
                <article
                  key={entry.id}
                  id={`group-board-entry-${entry.id}`}
                  role="listitem"
                  className={`group-board-item${highlightedId === entry.id ? " is-highlighted" : ""}`}
                  data-kind={entry.kind}
                  data-status={entry.status}
                >
                  <div className="group-board-item-head">
                    <span className="group-board-badge" data-kind={entry.kind}>{boardText(KIND_KEY[entry.kind])}</span>
                    <span className="group-board-status" data-status={entry.status}>
                      {entry.status === "claimed" && assignee
                        ? boardText("groupBoard.claimedBy", { name: assignee })
                        : boardText(STATUS_KEY[entry.status])}
                    </span>
                    {leaseText ? <span className="group-board-lease">{leaseText}</span> : null}
                    {entry.updatedAt ? <time className="group-board-time">{formatBoardTime(entry.updatedAt, now)}</time> : null}
                  </div>

                  {isEditing ? (
                    <BoardSummaryForm
                      className="group-board-edit-form"
                      value={editing.summary}
                      busy={isBusy}
                      stale={editing.baseVersion !== entry.version}
                      header={editing.baseVersion !== entry.version && (
                        <div role="alert">
                          {boardText("groupBoard.conflictRefreshed")}
                          <p className="group-board-summary">{entry.summary}</p>
                          <button type="button" className="group-board-link-btn"
                            onClick={() => setEditing({ id: entry.id, baseVersion: entry.version, summary: entry.summary })}>
                            {boardText("groupBoard.refresh")}
                          </button>
                        </div>
                      )}
                      submitLabel={boardText("groupBoard.save")}
                      busyLabel={boardText("groupBoard.saving")}
                      onChange={(value) => {
                        setEditing((cur) => (cur && cur.id === entry.id ? { ...cur, summary: value } : cur));
                        if (actionError) setActionError("");
                      }}
                      onCancel={() => setEditing(null)}
                      onSubmit={() => submitEdit(entry)}
                    />
                  ) : (
                    <p className="group-board-summary">{entry.summary}</p>
                  )}

                  {!isEditing && entry.refs?.length ? (
                    <div className="group-board-refs">
                      {entry.refs.map((ref) => {
                        const url = ref.kind === "url" ? safeExternalUrl(ref.id) : null;
                        if (ref.kind === "url" && !url) return null;
                        const clickable = (ref.kind === "message" && Boolean(onJumpMessage)) || ref.kind === "entry" || Boolean(url);
                        const icon = ref.kind === "message" ? <MessageSquare size={11} aria-hidden="true" />
                          : ref.kind === "entry" ? <Hash size={11} aria-hidden="true" />
                            : <ExternalLink size={11} aria-hidden="true" />;
                        return clickable ? (
                          <button key={`${ref.kind}:${ref.id}`} type="button" className="group-board-ref" title={ref.id} onClick={() => openRef(ref)}>
                            {icon}<span>{refDisplayLabel(ref)}</span>
                          </button>
                        ) : (
                          <span key={`${ref.kind}:${ref.id}`} className="group-board-ref is-static" title={ref.id}>
                            {icon}<span>{refDisplayLabel(ref)}</span>
                          </span>
                        );
                      })}
                    </div>
                  ) : null}

                  <div className="group-board-item-foot">
                    <span className="group-board-author">{actorDisplayName(entry.authorId, bots, initial)}</span>
                    {!archived && !isEditing ? (
                      <div className="group-board-item-actions">
                        {confirmDeleteId === entry.id ? (
                          <>
                            <button type="button" className="group-board-action is-danger" disabled={Boolean(busyEntryId)} onClick={() => deleteEntry(entry)}>
                              {boardText("groupBoard.confirmDelete")}
                            </button>
                            <button type="button" className="group-board-action" disabled={Boolean(busyEntryId)} onClick={() => setConfirmDeleteId("")}>
                              {boardText("groupBoard.cancel")}
                            </button>
                          </>
                        ) : (
                          <>
                            {entryActive ? (
                              <>
                                <button type="button" className="group-board-action is-done" disabled={Boolean(busyEntryId)} onClick={() => resolveEntry(entry, "done")}>
                                  <Check size={12} aria-hidden="true" /><span>{boardText("groupBoard.complete")}</span>
                                </button>
                                <button
                                  type="button"
                                  className="group-board-action"
                                  disabled={Boolean(busyEntryId)}
                                  onClick={() => {
                                    setActionError("");
                                    setConfirmDeleteId("");
                                    setEditing({ id: entry.id, baseVersion: entry.version, summary: entry.summary });
                                  }}
                                >
                                  <Pencil size={12} aria-hidden="true" /><span>{boardText("groupBoard.edit")}</span>
                                </button>
                                <button type="button" className="group-board-action" disabled={Boolean(busyEntryId)} onClick={() => resolveEntry(entry, "dismissed")}>
                                  <span>{boardText("groupBoard.dismiss")}</span>
                                </button>
                              </>
                            ) : null}
                            <button
                              type="button"
                              className="group-board-action is-danger-hover"
                              aria-label={boardText("groupBoard.delete")}
                              disabled={Boolean(busyEntryId)}
                              onClick={() => setConfirmDeleteId(entry.id)}
                            >
                              <Trash2 size={12} aria-hidden="true" /><span>{boardText("groupBoard.delete")}</span>
                            </button>
                          </>
                        )}
                      </div>
                    ) : null}
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </div>
    </>
  );

  if (phone && typeof document !== "undefined") {
    return createPortal(
      <div className="collab-sheet-overlay" onClick={(event) => { if (event.target === event.currentTarget) close(); }}>
        <section ref={sheetRef} id="group-board-panel" tabIndex={-1} role="dialog" aria-modal="true" aria-label={panelAria} className="collab-sheet group-board-sheet" style={swipe.sheetStyle}>
          <div className="collab-sheet-drag" {...swipe.dragHandlers}>
            <span className="collab-sheet-grabber" aria-hidden="true" />
            {headerNode}
          </div>
          {panelBody}
        </section>
      </div>,
      document.body,
    );
  }

  return (
    <>
      {headerNode}
      {panelBody}
    </>
  );
}
