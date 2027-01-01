// Reusable "换人接手" picker: modal dialog on desktop, keyboard-safe bottom sheet on mobile.
import { useEffect, useRef, useState, type FormEvent } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronDown, X } from "lucide-react";
import type { CliEngine } from "../../../shared/cli-agents";
import {
  formatTeamStopReason,
  type CliTeamHandoffPreview,
  type CliTeamHandoffRequest,
  type CliTeamHandoffResult,
  type CliTeamStopReason,
} from "../cli-agents/team";
import { addBackStep } from "../android-back";
import { memberLabel } from "../bot-collaborations";
import { CliApiError, cliErrorText, fetchWorkerHandoff, handoffTeamWorker } from "../cli-agents/api";
import { useSheetSwipeDown } from "../cli-agents/RequestCard";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import { usePhoneWidth } from "../cli-agents/use-phone-width";
import { Dialog } from "../ui/Dialog";
import { useModalFocus } from "../ui/modal-layer";
import { approvalButton } from "../ui/overlay";
import "./worker-handoff.css";

export interface WorkerHandoffTarget {
  runId: string;
  workerName: string;
  engine: CliEngine;
  title?: string;
  stop?: CliTeamStopReason;
}

export interface WorkerHandoffDialogProps {
  target: WorkerHandoffTarget;
  onClose(): void;
  onSuccess(result: CliTeamHandoffResult): void | Promise<void>;
  loadPreview?(runId: string, workerName: string, signal?: AbortSignal): Promise<CliTeamHandoffPreview>;
  submitHandoff?(runId: string, workerName: string, payload: CliTeamHandoffRequest): Promise<CliTeamHandoffResult>;
}

const UNCERTAIN_STATUSES = new Set([0, 408, 502, 504]);

interface BriefSection {
  heading?: string;
  body: string;
}

function parseBriefSections(raw: string): BriefSection[] {
  const text = raw.trim();
  if (!text) return [];
  const sections: BriefSection[] = [];
  let heading: string | undefined;
  let lines: string[] = [];
  const flush = () => {
    const body = lines.join("\n").trim();
    if (heading || body) sections.push({ ...(heading ? { heading } : {}), body });
    lines = [];
  };
  for (const line of text.split(/\r?\n/)) {
    const match = /^##\s+(.+?)\s*$/.exec(line);
    if (match) {
      flush();
      heading = match[1];
    } else {
      lines.push(line);
    }
  }
  flush();
  return sections;
}

function isDarkDocument(): boolean {
  if (typeof document === "undefined") return false;
  if (document.documentElement.dataset.dark === "1") return true;
  return Boolean(document.querySelector('[data-dark="1"]'));
}

export function WorkerHandoffDialog({
  target,
  onClose,
  onSuccess,
  loadPreview = fetchWorkerHandoff,
  submitHandoff = handoffTeamWorker,
}: WorkerHandoffDialogProps) {
  const phone = usePhoneWidth();
  const [preview, setPreview] = useState<CliTeamHandoffPreview | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState("");
  const [loadNonce, setLoadNonce] = useState(0);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [note, setNote] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState("");

  const submittingRef = useRef(false);
  const requestIdRef = useRef<{ signature: string; id: string } | null>(null);
  const imeEndedAt = useRef(0);
  const sheetRef = useRef<HTMLElement>(null);

  const swipe = useSheetSwipeDown(phone && !submitting ? onClose : undefined);
  useModalFocus(phone, sheetRef);

  // Android back closes the mobile sheet unless a submission is in flight.
  useEffect(() => {
    if (!phone) return;
    return addBackStep(() => {
      if (!submittingRef.current) onClose();
      return true;
    });
  }, [phone, onClose]);

  useEffect(() => {
    if (!phone) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing && !submittingRef.current) {
        event.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [phone, onClose]);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setLoadError("");
    void loadPreview(target.runId, target.workerName, controller.signal)
      .then((data) => {
        if (controller.signal.aborted) return;
        setPreview(data);
        setSelectedIndex(0);
        setLoading(false);
      })
      .catch((cause) => {
        if (controller.signal.aborted) return;
        setLoadError(cliErrorText(cause, "暂时读不到交接信息"));
        setLoading(false);
      });
    return () => controller.abort();
  }, [loadPreview, target.runId, target.workerName, loadNonce]);

  const suggestions = preview?.suggestions ?? [];
  const selected = suggestions[selectedIndex] ?? suggestions[0] ?? null;
  const stopLine = formatTeamStopReason(target.stop);
  const confirmLabel = selected
    ? submitting
      ? `正在交给 ${memberLabel(selected.engine)}…`
      : `交给 ${memberLabel(selected.engine)}`
    : "换人接手";
  const canSubmit = !loading && !loadError && Boolean(selected) && !submitting;

  const submit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (!selected || submittingRef.current || loading || loadError) return;
    submittingRef.current = true;
    setSubmitting(true);
    setSubmitError("");

    const trimmedNote = note.trim();
    const signature = `${selected.engine}:${selected.accountId ?? ""}:${trimmedNote}`;
    if (!requestIdRef.current || requestIdRef.current.signature !== signature) {
      requestIdRef.current = { signature, id: crypto.randomUUID() };
    }
    const requestId = requestIdRef.current.id;

    try {
      const result = await submitHandoff(target.runId, target.workerName, {
        requestId,
        engine: selected.engine,
        ...(selected.accountId ? { accountId: selected.accountId } : {}),
        ...(trimmedNote ? { note: trimmedNote } : {}),
      });
      requestIdRef.current = null;
      await onSuccess(result);
      submittingRef.current = false;
      setSubmitting(false);
      onClose();
    } catch (cause) {
      // Keep the same requestId only on ambiguous transport failures; clear on definitive server rejection (409/400) so retry works cleanly.
      const status = cause instanceof CliApiError ? cause.status : (typeof cause === "object" && cause && "status" in cause ? Number((cause as { status?: unknown }).status) : -1);
      if (!UNCERTAIN_STATUSES.has(status)) {
        requestIdRef.current = null;
      }
      submittingRef.current = false;
      setSubmitting(false);
      setSubmitError(cliErrorText(cause, "换人接手失败，请重试"));
    }
  };

  const subtitle = [
    memberLabel(target.engine),
    target.workerName,
    stopLine,
  ].filter(Boolean).join(" · ");

  const content = (
    <form className="handoff-form" onSubmit={(event) => void submit(event)}>
      <div className="handoff-body">
        {subtitle ? <p className="handoff-context">{subtitle}</p> : null}

        {loading ? (
          <p className="handoff-quiet" role="status">正在读取交接信息…</p>
        ) : loadError ? (
          <div className="handoff-load-error">
            <p className="handoff-error" role="alert">{loadError}</p>
            <button type="button" className="handoff-retry" onClick={() => setLoadNonce((n) => n + 1)}>
              重试
            </button>
          </div>
        ) : (
          <>
            {suggestions.length > 0 ? (
              <div className="handoff-options" role="radiogroup" aria-label="选择接手的 Agent">
                {suggestions.map((option, index) => {
                  const chosen = index === selectedIndex;
                  const optionKey = `${option.engine}:${option.accountId ?? ""}:${index}`;
                  const label = memberLabel(option.engine);
                  return (
                    <button
                      type="button"
                      role="radio"
                      key={optionKey}
                      className="handoff-option"
                      aria-checked={chosen}
                      data-selected={chosen ? "1" : undefined}
                      disabled={submitting}
                      onClick={() => {
                        setSelectedIndex(index);
                        if (submitError) setSubmitError("");
                      }}
                    >
                      <HarnessMark agentId={option.engine} size="sm" />
                      <span className="handoff-option-copy">
                        <strong>{label}</strong>
                        {option.accountName ? <small>{option.accountName}</small> : null}
                      </span>
                      {index === 0 && suggestions.length > 1 ? (
                        <span className="handoff-option-rec">推荐</span>
                      ) : null}
                      <span className="handoff-option-check" aria-hidden="true">
                        {chosen ? <Check size={15} /> : null}
                      </span>
                    </button>
                  );
                })}
              </div>
            ) : (
              <p className="handoff-error" role="alert">当前没有可接手的 Agent</p>
            )}

            <input
              type="text"
              className="handoff-note"
              value={note}
              maxLength={500}
              disabled={submitting}
              aria-label="补充说明"
              placeholder="补充一句给接手人（可选）"
              onChange={(event) => setNote(event.target.value)}
              onFocus={(event) => {
                if (phone) {
                  event.currentTarget.scrollIntoView({ block: "nearest" });
                }
              }}
              onCompositionEnd={() => { imeEndedAt.current = Date.now(); }}
              onKeyDown={(event) => {
                if (event.key === "Enter" && (event.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150)) {
                  event.preventDefault();
                }
              }}
            />

            <details className="handoff-brief">
              <summary className="handoff-brief-summary">
                <span>交接内容</span>
                {preview && preview.files > 0 ? (
                  <small>{preview.files} 个未提交文件</small>
                ) : null}
                <ChevronDown size={15} className="handoff-brief-chevron" aria-hidden="true" />
              </summary>
              <div className="handoff-brief-body">
                {(() => {
                  const sections = parseBriefSections(preview?.brief ?? "");
                  if (!sections.length) return <div className="handoff-brief-text">暂无交接摘要</div>;
                  return sections.map((section, idx) => (
                    <div className="handoff-brief-section" key={`${section.heading ?? "body"}:${idx}`}>
                      {section.heading ? <h4 className="handoff-brief-heading">{section.heading}</h4> : null}
                      {section.body ? <div className="handoff-brief-text">{section.body}</div> : null}
                    </div>
                  ));
                })()}
              </div>
            </details>
          </>
        )}

        {submitError ? (
          <p className="handoff-error" role="alert">{submitError}</p>
        ) : null}
      </div>

      <div className="handoff-footer">
        <button
          type="button"
          className="handoff-cancel"
          disabled={submitting}
          onClick={onClose}
        >
          取消
        </button>
        <button
          type="submit"
          className="handoff-confirm"
          {...approvalButton(!canSubmit)}
          disabled={!canSubmit}
        >
          {confirmLabel}
        </button>
      </div>
    </form>
  );

  if (phone && typeof document !== "undefined") {
    return createPortal(
      <div
        className="collab-sheet-overlay handoff-sheet-overlay"
        data-dark={isDarkDocument() ? "1" : "0"}
        onClick={(event) => {
          if (event.target === event.currentTarget && !submittingRef.current) onClose();
        }}
      >
        <section
          ref={sheetRef}
          tabIndex={-1}
          role="dialog"
          aria-modal="true"
          aria-label="换人接手"
          className="collab-sheet handoff-sheet"
          style={swipe.sheetStyle}
        >
          <div className="collab-sheet-drag handoff-sheet-head" {...swipe.dragHandlers}>
            <span className="collab-sheet-grabber" aria-hidden="true" />
            <div className="handoff-sheet-title-row">
              <h2>换人接手</h2>
              <button
                type="button"
                className="handoff-sheet-close"
                aria-label="关闭"
                disabled={submitting}
                onClick={onClose}
              >
                <X size={17} />
              </button>
            </div>
          </div>
          {content}
        </section>
      </div>,
      document.body,
    );
  }

  return (
    <Dialog
      open
      onClose={onClose}
      title="换人接手"
      busy={submitting}
      className="handoff-dialog"
      bodyClassName="mt-3"
    >
      {content}
    </Dialog>
  );
}
