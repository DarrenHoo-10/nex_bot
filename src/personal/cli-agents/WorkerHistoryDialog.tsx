// Modal dialog to preview and batch-archive or batch-restore historical collaboration
// worker sessions. Explicitly preview-only on open; mutations require user selection
// and confirmation via the Archive or Restore buttons.
import { useCallback, useEffect, useId, useMemo, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { AlertTriangle, Archive, ArchiveRestore, CheckCircle2, LoaderCircle, RefreshCw, X } from "lucide-react";
import { applyWorkerHistory, CliApiError, cliErrorText, previewWorkerHistory } from "./api";
import { HarnessMark } from "./tokendance/HarnessMark";
import {
  filterWorkerHistory,
  isWorkerHistoryUnsupportedStatus,
  notifyCliSessionsChanged,
  optimisticallyApplyWorkerHistory,
  reconcileWorkerHistorySelection,
  WORKER_HISTORY_BATCH_LIMIT,
  workerHistoryCounts,
  workerHistoryEngineLabel,
  type WorkerHistoryFilter,
  type WorkerHistoryItem,
  type WorkerHistoryMutationAction,
} from "./worker-history";
import { formatWorkerHistoryTime, workerHistoryText } from "./worker-history-i18n";

export interface WorkerHistoryDialogProps {
  open: boolean;
  onClose(): void;
  /** Optional direct refresh callback for the NexAgent session list. */
  onSessionsChanged?(): void | Promise<void>;
  /** Optional CSS token overrides inherited from `.cli-app`. */
  themeVars?: CSSProperties;
  /** Explicit dark mode flag; defaults to `document.documentElement.dataset.dark === "1"`. */
  dark?: boolean;
}

interface NoticeBanner {
  tone: "success" | "partial" | "error";
  text: string;
  detail?: string;
  retryPreview?: boolean;
}

function formatError(cause: unknown, fallbackKey: "workerHistory.loadFailed" | "workerHistory.actionFailed"): string {
  if (cause instanceof CliApiError && isWorkerHistoryUnsupportedStatus(cause.status, cause.code)) {
    return workerHistoryText("workerHistory.unsupported");
  }
  return cliErrorText(cause, workerHistoryText(fallbackKey));
}

function isAbortError(cause: unknown): boolean {
  return Boolean(cause && typeof cause === "object" && "name" in cause && (cause as { name?: unknown }).name === "AbortError");
}

function resolveDark(explicit?: boolean): boolean {
  if (typeof explicit === "boolean") return explicit;
  if (typeof document === "undefined") return false;
  return document.documentElement.dataset.dark === "1" || document.querySelector('.workspace-stage[data-dark="1"]') !== null;
}

export function WorkerHistoryDialog({
  open,
  onClose,
  onSessionsChanged,
  themeVars,
  dark,
}: WorkerHistoryDialogProps) {
  const titleId = useId();
  const [items, setItems] = useState<WorkerHistoryItem[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(false);
  const [mutating, setMutating] = useState<WorkerHistoryMutationAction | null>(null);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  const [filter, setFilter] = useState<WorkerHistoryFilter>("all");
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set());
  const [failedKeys, setFailedKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [banner, setBanner] = useState<NoticeBanner | null>(null);
  const [loadFailedEmpty, setLoadFailedEmpty] = useState(false);

  const selectAllRef = useRef<HTMLInputElement>(null);
  const previewAbortRef = useRef<AbortController | null>(null);
  const mountedRef = useRef(true);
  const openRef = useRef(open);
  openRef.current = open;
  const sessionSeqRef = useRef(0);
  const previewSeqRef = useRef(0);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const onSessionsChangedRef = useRef(onSessionsChanged);
  onSessionsChangedRef.current = onSessionsChanged;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      previewAbortRef.current?.abort();
      previewAbortRef.current = null;
    };
  }, []);

  const loadPreview = useCallback(async (options?: { reset?: boolean }) => {
    previewAbortRef.current?.abort();
    const controller = new AbortController();
    previewAbortRef.current = controller;
    const sessionSeq = sessionSeqRef.current;
    const seq = ++previewSeqRef.current;
    setLoading(true);
    if (options?.reset) {
      setLoaded(false);
      setLoadFailedEmpty(false);
      setBanner(null);
      setFailedKeys(new Set());
    } else {
      setBanner((current) => (current?.retryPreview ? null : current));
    }
    try {
      const next = await previewWorkerHistory(controller.signal);
      if (!mountedRef.current || !openRef.current || sessionSeq !== sessionSeqRef.current || seq !== previewSeqRef.current) return;
      setItems(next);
      setLoaded(true);
      setLoadFailedEmpty(false);
      setFailedKeys(new Set());
      if (!options?.reset) setBanner(null);
      const validKeys = new Set(next.map((item) => item.key));
      setSelected((current) => {
        if (options?.reset || current.size === 0) return new Set();
        const kept = new Set<string>();
        for (const key of current) {
          if (validKeys.has(key)) kept.add(key);
        }
        return kept;
      });
    } catch (cause) {
      if (isAbortError(cause)) return;
      if (!mountedRef.current || !openRef.current || sessionSeq !== sessionSeqRef.current || seq !== previewSeqRef.current) return;
      const message = formatError(cause, "workerHistory.loadFailed");
      setBanner({ tone: "error", text: message, retryPreview: true });
      if (options?.reset) {
        setItems([]);
        setLoaded(true);
        setLoadFailedEmpty(true);
      }
    } finally {
      if (previewAbortRef.current === controller) previewAbortRef.current = null;
      if (mountedRef.current && sessionSeq === sessionSeqRef.current && seq === previewSeqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    sessionSeqRef.current += 1;
    previewAbortRef.current?.abort();
    previewAbortRef.current = null;
    if (!open) {
      setMutating(null);
      setProgress(null);
      return;
    }
    setItems([]);
    setSelected(new Set());
    setFailedKeys(new Set());
    setFilter("all");
    setBanner(null);
    setLoadFailedEmpty(false);
    setMutating(null);
    setProgress(null);
    void loadPreview({ reset: true });
  }, [open, loadPreview]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopPropagation();
      if (!mutating) onCloseRef.current();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, mutating]);

  const counts = useMemo(() => workerHistoryCounts(items), [items]);
  const visibleItems = useMemo(() => filterWorkerHistory(items, filter), [items, filter]);

  const visibleSelected = useMemo(
    () => visibleItems.filter((item) => selected.has(item.key)),
    [visibleItems, selected],
  );
  const selectedUnarchived = useMemo(
    () => visibleSelected.filter((item) => !item.archived),
    [visibleSelected],
  );
  const selectedArchived = useMemo(
    () => visibleSelected.filter((item) => item.archived),
    [visibleSelected],
  );

  const allVisibleSelected = visibleItems.length > 0 && visibleSelected.length === visibleItems.length;
  const someVisibleSelected = visibleSelected.length > 0 && visibleSelected.length < visibleItems.length;

  useEffect(() => {
    if (selectAllRef.current) {
      selectAllRef.current.indeterminate = someVisibleSelected;
    }
  }, [someVisibleSelected]);

  const busy = mutating !== null;

  const toggleItem = (key: string) => {
    if (busy) return;
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const toggleSelectAllVisible = () => {
    if (busy || visibleItems.length === 0) return;
    setSelected((current) => {
      const next = new Set(current);
      if (allVisibleSelected) {
        for (const item of visibleItems) next.delete(item.key);
      } else {
        for (const item of visibleItems) next.add(item.key);
      }
      return next;
    });
  };

  const runBatchAction = async (action: WorkerHistoryMutationAction) => {
    if (busy || loading) return;
    const targets = (action === "archive" ? selectedUnarchived : selectedArchived).map(({ key, lastActivityAt }) => ({
      key,
      lastActivityAt,
    }));
    if (!targets.length) return;

    const sessionSeq = sessionSeqRef.current;
    previewAbortRef.current?.abort();
    previewAbortRef.current = null;
    setMutating(action);
    setProgress(targets.length > WORKER_HISTORY_BATCH_LIMIT ? { done: 0, total: targets.length } : null);
    setBanner(null);

    try {
      const outcome = await applyWorkerHistory(action, targets, {
        onProgress: targets.length > WORKER_HISTORY_BATCH_LIMIT
          ? (done, total) => {
            if (mountedRef.current && openRef.current && sessionSeq === sessionSeqRef.current) {
              setProgress({ done, total });
            }
          }
          : undefined,
      });

      if (outcome.succeeded.length > 0) {
        notifyCliSessionsChanged();
        void Promise.resolve(onSessionsChangedRef.current?.()).catch(() => undefined);
      }

      if (!mountedRef.current || !openRef.current || sessionSeq !== sessionSeqRef.current) return;

      const errorDetail = outcome.error !== undefined ? formatError(outcome.error, "workerHistory.actionFailed") : undefined;
      let nextBanner: NoticeBanner;
      if (outcome.succeeded.length > 0 && outcome.failed.length === 0) {
        nextBanner = {
          tone: "success",
          text: workerHistoryText(
            action === "archive" ? "workerHistory.archivedAll" : "workerHistory.restoredAll",
            { count: outcome.succeeded.length },
          ),
        };
      } else if (outcome.succeeded.length > 0 && outcome.failed.length > 0) {
        nextBanner = {
          tone: "partial",
          text: workerHistoryText(
            action === "archive" ? "workerHistory.archivedPartial" : "workerHistory.restoredPartial",
            { succeeded: outcome.succeeded.length, failed: outcome.failed.length },
          ),
          ...(errorDetail ? { detail: errorDetail } : {}),
        };
      } else {
        nextBanner = {
          tone: "error",
          text: workerHistoryText(
            action === "archive" ? "workerHistory.archiveFailedCount" : "workerHistory.restoreFailedCount",
            { count: outcome.failed.length || targets.length },
          ),
          ...(errorDetail ? { detail: errorDetail } : {}),
        };
      }

      // Refresh preview from Core so item states reflect authoritative server truth.
      const refreshSeq = ++previewSeqRef.current;
      try {
        const refreshed = await previewWorkerHistory();
        if (!mountedRef.current || !openRef.current || sessionSeq !== sessionSeqRef.current || refreshSeq !== previewSeqRef.current) return;
        const refreshedKeys = new Set(refreshed.map((item) => item.key));
        setItems(refreshed);
        setLoaded(true);
        setLoadFailedEmpty(false);
        setSelected((current) => reconcileWorkerHistorySelection(current, outcome.succeeded, outcome.failed, refreshed));
        setFailedKeys(new Set(outcome.failed.filter((key) => refreshedKeys.has(key))));
        setBanner(nextBanner);
      } catch (refreshCause) {
        if (!mountedRef.current || !openRef.current || sessionSeq !== sessionSeqRef.current) return;
        const fallbackItems = optimisticallyApplyWorkerHistory(items, action, outcome.succeeded);
        const fallbackKeys = new Set(fallbackItems.map((item) => item.key));
        setItems(fallbackItems);
        setSelected((current) => reconcileWorkerHistorySelection(current, outcome.succeeded, outcome.failed, fallbackItems));
        setFailedKeys(new Set(outcome.failed.filter((key) => fallbackKeys.has(key))));
        const refreshNote = workerHistoryText("workerHistory.refreshFailed");
        const refreshDetail = formatError(refreshCause, "workerHistory.loadFailed");
        setBanner({
          ...nextBanner,
          detail: [nextBanner.detail, `${refreshNote}：${refreshDetail}`].filter(Boolean).join(" · "),
          retryPreview: true,
        });
      }
    } catch (cause) {
      if (isAbortError(cause)) return;
      if (!mountedRef.current || !openRef.current || sessionSeq !== sessionSeqRef.current) return;
      setBanner({
        tone: "error",
        text: formatError(cause, "workerHistory.actionFailed"),
      });
    } finally {
      if (mountedRef.current && sessionSeq === sessionSeqRef.current) {
        setMutating(null);
        setProgress(null);
      }
    }
  };

  if (!open || typeof document === "undefined") return null;

  const isDark = resolveDark(dark);
  const nowMs = Date.now();
  const showFilterTabs = counts.total > 0 && counts.unarchived > 0 && counts.archived > 0;
  const emptyText = counts.total === 0
    ? workerHistoryText("workerHistory.empty")
    : filter === "unarchived"
      ? workerHistoryText("workerHistory.emptyUnarchived")
      : workerHistoryText("workerHistory.emptyArchived");

  const progressSuffix = progress && progress.total > WORKER_HISTORY_BATCH_LIMIT
    ? ` (${progress.done}/${progress.total})`
    : "";
  const archiveLabel = mutating === "archive"
    ? `${workerHistoryText("workerHistory.archiving")}${progressSuffix}`
    : selectedUnarchived.length > 0
      ? workerHistoryText("workerHistory.archiveCount", { count: selectedUnarchived.length })
      : workerHistoryText("workerHistory.archive");
  const restoreLabel = mutating === "restore"
    ? `${workerHistoryText("workerHistory.restoring")}${progressSuffix}`
    : selectedArchived.length > 0
      ? workerHistoryText("workerHistory.restoreCount", { count: selectedArchived.length })
      : workerHistoryText("workerHistory.restore");

  const summaryText = visibleSelected.length > 0
    ? workerHistoryText("workerHistory.selectedCount", { selected: visibleSelected.length, total: visibleItems.length })
    : workerHistoryText("workerHistory.totalCount", { total: visibleItems.length });

  return createPortal(
    <div
      className="modal-backdrop na-pm-backdrop na-wh-backdrop"
      data-dark={isDark ? "1" : undefined}
      onPointerDown={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div
        className="modal na-project-manager na-wh-dialog"
        style={themeVars}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
      >
        <header className="na-pm-head">
          <div className="na-pm-title">
            <h3 id={titleId}>{workerHistoryText("workerHistory.title")}</h3>
          </div>
          <div className="na-wh-head-actions">
            <button
              type="button"
              className="na-pm-close"
              aria-label={workerHistoryText("workerHistory.refresh")}
              title={workerHistoryText("workerHistory.refresh")}
              disabled={busy || loading}
              onClick={() => void loadPreview()}
            >
              <RefreshCw size={15} className={loading ? "na-wh-spin" : undefined} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="na-pm-close"
              aria-label={workerHistoryText("workerHistory.close")}
              title={workerHistoryText("workerHistory.close")}
              disabled={busy}
              onClick={onClose}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>
        </header>

        {banner ? (
          <div
            className="na-wh-banner"
            data-tone={banner.tone}
            role={banner.tone === "success" ? "status" : "alert"}
          >
            <span className="na-wh-banner-icon" aria-hidden="true">
              {banner.tone === "success" ? <CheckCircle2 size={14} /> : <AlertTriangle size={14} />}
            </span>
            <div className="na-wh-banner-copy">
              <span>{banner.text}</span>
              {banner.detail ? <small>{banner.detail}</small> : null}
            </div>
            {banner.retryPreview ? (
              <button
                type="button"
                className="na-wh-banner-btn"
                disabled={busy || loading}
                onClick={() => void loadPreview({ reset: loadFailedEmpty })}
              >
                {workerHistoryText("workerHistory.retry")}
              </button>
            ) : (
              <button
                type="button"
                className="na-wh-banner-dismiss"
                aria-label={workerHistoryText("workerHistory.dismissNotice")}
                onClick={() => setBanner(null)}
              >
                <X size={13} aria-hidden="true" />
              </button>
            )}
          </div>
        ) : null}

        {showFilterTabs ? (
          <div className="na-wh-filters" role="tablist" aria-label={workerHistoryText("workerHistory.filterLabel")}>
            {([
              { id: "all", label: workerHistoryText("workerHistory.filterAll"), count: counts.total },
              { id: "unarchived", label: workerHistoryText("workerHistory.filterUnarchived"), count: counts.unarchived },
              { id: "archived", label: workerHistoryText("workerHistory.filterArchived"), count: counts.archived },
            ] as const).map((tab) => (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={filter === tab.id}
                disabled={busy}
                onClick={() => setFilter(tab.id)}
              >
                <span>{tab.label}</span>
                <small>{tab.count}</small>
              </button>
            ))}
          </div>
        ) : null}

        {loaded && visibleItems.length > 0 ? (
          <div className="na-pm-toolbar">
            <label className="na-pm-select-all">
              <input
                ref={selectAllRef}
                type="checkbox"
                checked={allVisibleSelected}
                disabled={busy}
                onChange={toggleSelectAllVisible}
                aria-label={workerHistoryText("workerHistory.selectAll")}
              />
              <span>{workerHistoryText("workerHistory.selectAll")}</span>
            </label>
            <span className="na-pm-summary">{summaryText}</span>
          </div>
        ) : null}

        <div className="na-pm-list na-wh-list" aria-busy={loading || busy}>
          {loading && !loaded ? (
            <div className="na-wh-state" role="status">
              <LoaderCircle size={16} className="na-wh-spin" aria-hidden="true" />
              <span>{workerHistoryText("workerHistory.loading")}</span>
            </div>
          ) : loadFailedEmpty && !loading ? (
            <div className="na-wh-state is-error">
              <button
                type="button"
                className="na-pm-btn"
                disabled={loading}
                onClick={() => void loadPreview({ reset: true })}
              >
                <RefreshCw size={14} aria-hidden="true" />
                <span>{workerHistoryText("workerHistory.retry")}</span>
              </button>
            </div>
          ) : visibleItems.length === 0 ? (
            <p className="cli-empty na-wh-empty" role="status">{emptyText}</p>
          ) : (
            visibleItems.map((item) => {
              const isPicked = selected.has(item.key);
              const isFailed = failedKeys.has(item.key);
              const displayTitle = item.title.trim() || workerHistoryText("workerHistory.untitled");
              const engineLabel = workerHistoryEngineLabel(item.engine);
              const timeText = formatWorkerHistoryTime(item.lastActivityAt, nowMs);
              const metaLine = timeText ? `${engineLabel} · ${timeText}` : engineLabel;

              return (
                <div
                  key={item.key}
                  className="na-pm-row na-wh-row"
                  data-wh-key={item.key}
                  data-archived={item.archived ? "1" : undefined}
                  data-picked={isPicked ? "1" : undefined}
                  data-failed={isFailed ? "1" : undefined}
                  onClick={() => toggleItem(item.key)}
                >
                  <input
                    type="checkbox"
                    checked={isPicked}
                    disabled={busy}
                    onClick={(event) => event.stopPropagation()}
                    onChange={() => toggleItem(item.key)}
                    aria-label={workerHistoryText("workerHistory.selectItem", { title: displayTitle })}
                  />
                  <span className="na-wh-engine" aria-hidden="true">
                    <HarnessMark agentId={item.engine} size="sm" />
                  </span>
                  <span className="na-wh-row-copy">
                    <span className="na-pm-name" title={displayTitle}>{displayTitle}</span>
                    <small className="na-wh-row-sub">{metaLine}</small>
                  </span>
                  <span className="na-pm-meta">
                    {isFailed ? (
                      <span className="na-pm-flag na-wh-flag-failed">
                        {workerHistoryText("workerHistory.statusFailed")}
                      </span>
                    ) : null}
                    <span className="na-pm-flag" data-tone={item.archived ? "archived" : "active"}>
                      {workerHistoryText(item.archived ? "workerHistory.statusArchived" : "workerHistory.statusUnarchived")}
                    </span>
                  </span>
                </div>
              );
            })
          )}
        </div>

        <footer className="na-pm-footer na-wh-footer">
          <div className="na-pm-actions">
            <button
              type="button"
              className="na-pm-btn"
              disabled={busy || loading || selectedUnarchived.length === 0}
              onClick={() => void runBatchAction("archive")}
            >
              {mutating === "archive"
                ? <LoaderCircle size={14} className="na-wh-spin" aria-hidden="true" />
                : <Archive size={14} aria-hidden="true" />}
              <span>{archiveLabel}</span>
            </button>
            <button
              type="button"
              className="na-pm-btn"
              disabled={busy || loading || selectedArchived.length === 0}
              onClick={() => void runBatchAction("restore")}
            >
              {mutating === "restore"
                ? <LoaderCircle size={14} className="na-wh-spin" aria-hidden="true" />
                : <ArchiveRestore size={14} aria-hidden="true" />}
              <span>{restoreLabel}</span>
            </button>
          </div>
          <button
            type="button"
            className="na-pm-btn na-pm-done"
            disabled={busy}
            onClick={onClose}
          >
            {workerHistoryText("workerHistory.done")}
          </button>
        </footer>
      </div>
    </div>,
    document.body,
  );
}
