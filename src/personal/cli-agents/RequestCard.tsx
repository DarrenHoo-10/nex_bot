import { useModalFocus } from "../ui/modal-layer";
import { approvalButton, canHandleApprovalKey, useApprovalKeyGuard } from "../ui/overlay";
import { addBackStep } from "../android-back";
// One permission or question request of a session.
// Pending permission & question requests open as an independent modal (bottom sheet on mobile,
// centered dialog on desktop) with a minimize pill to peek back at the transcript, and an
// outside "详情" button for truncated options/commands.
// Questions go one at a time (docs/plans/2026-12-16-tone-ui-redesign.md §9.4): the next one slides
// in as the card eases to its height, the step number rolls, a single choice shows its pick before
// moving on, and a free answer is always the last row. Enter takes the primary action, Esc minimizes.
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent, type RefObject } from "react";
import { Check, ChevronDown, ChevronRight, ChevronUp, Clock3, RotateCcw, X } from "lucide-react";
import { ConversationActionButton } from "../components/ConversationActionButton";
import { SecretCard } from "../components/SecretCards";
import { PlushTabMark } from "../components/WorkspaceTabs";
import { parseCliKey, type CliAnswerDecision, type CliRequestQuestion } from "../../../shared/cli-agents";
import { prefersReducedMotion, RollText, useHoverLens } from "../ui/motion";
import { DiffBlock } from "../ui/code-block";
import { diffFile, parsePatch, type DiffFile } from "../ui/text-diff";
import { toolEdits } from "../../../shared/cli-tool-edits";
import { cliErrorText, CliApiError } from "./api";
import { usePhoneWidth } from "./use-phone-width";
import {
  formatAgentSheetTitle,
  GUIDANCE_UNCERTAIN_TEXT,
  isGuidanceUncertainError,
  parsePermissionDetail,
  splitQuestionHeading,
  type ParsedPermissionDetail,
} from "./waiting-queue";
import {
  answersComplete,
  answersFor,
  CARD_STATE_TEXT,
  cardState,
  MESSAGE_CONFIRM_TITLE,
  MESSAGE_CONFIRM_TOOL,
  OTHER_CHOICE,
  questionAnswered,
  toggleChoice,
  type OtherAnswers,
  type RequestRecord,
  type Selection,
} from "./requests";

export interface RequestCardSheetContext {
  /** Session or assistant name shown in the mobile sheet header. */
  who: string;
  /** Secondary line under the name, e.g. "项目 · 电脑" (omitted if empty). */
  meta?: string;
  /** Right-aligned remaining count in the header, e.g. "还有 1 件". */
  remainingLabel?: string;
  /** Optional heading override. */
  heading?: string;
  /** Locks primary buttons for 500ms after switching items to prevent accidental double-tap. */
  locked?: boolean;
  paneVisible?: boolean;
  retryWaiting?: () => void;
  /** 1-hour snooze handler ("稍后"). */
  onSnooze?(): void;
  /** Navigates into the underlying session ("打开会话"). */
  onOpenSession?(): void;
  /** Full-viewport backdrop scrim (true when opened from tray/TaskBoard/notification). */
  fullViewport?: boolean;
  /** Dismiss handler (backdrop tap, swipe down, Esc, Android back). */
  onClose?(): void;
}

export interface RequestCardProps {
  record: RequestRecord;
  now: number;
  /** Rejects with the error to show. `always` allows such calls for the rest of the session. */
  onAnswer(id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean): Promise<unknown>;
  /** Total pending requests currently queued in this session (shows `待审 1 / N` when > 1). */
  queueCount?: number;
  keepDraft?: boolean;
  /** When true, pending request collapses into a compact bar above the composer. */
  minimized?: boolean;
  onMinimize?(): void;
  onExpand?(): void;
  /** A lapsed request offers one way on: ask the session to raise it again (§11). */
  onRetry?(): void;
  onDismiss?(): void;
  /** Mobile bottom-sheet context shared between in-session modal, TaskBoard, and WaitingTray. */
  sheetContext?: RequestCardSheetContext;
}

/** Pointer drag-down gesture on a mobile bottom sheet grabber/header. */
export function useSheetSwipeDown(onDismiss: (() => void) | undefined) {
  const [dragY, setDragY] = useState(0);
  const stateRef = useRef<{ pointerId: number; startY: number; startTime: number } | null>(null);

  const onPointerDown = useCallback((event: ReactPointerEvent<HTMLElement>) => {
    if (!onDismiss || (event.pointerType === "mouse" && event.button !== 0)) return;
    if (event.target instanceof HTMLElement && event.target.closest("button, a, input, textarea")) return;
    stateRef.current = { pointerId: event.pointerId, startY: event.clientY, startTime: Date.now() };
    try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* ignore */ }
  }, [onDismiss]);

  const onPointerMove = useCallback((event: ReactPointerEvent<HTMLElement>) => {
    const cur = stateRef.current;
    if (!cur || cur.pointerId !== event.pointerId) return;
    const dy = Math.max(0, event.clientY - cur.startY);
    setDragY(dy);
  }, []);

  const finish = useCallback((event: ReactPointerEvent<HTMLElement>, cancelled: boolean) => {
    const cur = stateRef.current;
    if (!cur || cur.pointerId !== event.pointerId) return;
    stateRef.current = null;
    try { event.currentTarget.releasePointerCapture(event.pointerId); } catch { /* ignore */ }
    const dy = Math.max(0, event.clientY - cur.startY);
    const dt = Math.max(1, Date.now() - cur.startTime);
    setDragY(0);
    if (!cancelled && onDismiss && (dy > 72 || (dy > 32 && dy / dt > 0.45))) {
      onDismiss();
    }
  }, [onDismiss]);

  const onPointerUp = useCallback((event: ReactPointerEvent<HTMLElement>) => finish(event, false), [finish]);
  const onPointerCancel = useCallback((event: ReactPointerEvent<HTMLElement>) => finish(event, true), [finish]);

  const sheetStyle: CSSProperties | undefined = dragY > 0
    ? { transform: `translateY(${dragY}px)`, transition: "none" }
    : undefined;

  return {
    dragHandlers: { onPointerDown, onPointerMove, onPointerUp, onPointerCancel },
    sheetStyle,
  };
}

export function PermissionDetailBody({
  parsed,
  diffs,
  resetKey,
}: {
  parsed: ParsedPermissionDetail;
  diffs?: DiffFile[];
  resetKey: string;
}) {
  const [otherParamsOpen, setOtherParamsOpen] = useState(false);
  const [cwdExpanded, setCwdExpanded] = useState(false);

  useEffect(() => {
    setOtherParamsOpen(false);
    setCwdExpanded(false);
  }, [resetKey]);

  if (parsed.mode === "message") {
    return (
      <div className="na-perm-body na-message-confirm">
        <strong>{parsed.metaLines[0]}</strong>
        <div className="na-message-confirm-text">{parsed.rawText}</div>
        {parsed.result !== "full" && <div className="na-sheet-trunc-note" role="status">未收到完整消息，无法发送</div>}
      </div>
    );
  }

  const editAnalysis = parsed.editAnalysis;
  const effectiveDiffs = editAnalysis ? editAnalysis.diffs : diffs;
  const fileOps = editAnalysis?.fileOps ?? [];
  const hasStructuredEdits = Boolean(effectiveDiffs?.length || fileOps.length);

  return (
    <div className="na-perm-body">
      {hasStructuredEdits ? (
        <>
          <div className="na-sheet-diff-wrap">
            {fileOps.length > 0 ? (
              <div className="na-sheet-file-ops">
                {fileOps.map((op, idx) => (
                  <div key={idx} className={`na-sheet-file-op is-${op.kind}`}>{op.label}</div>
                ))}
              </div>
            ) : null}
            {effectiveDiffs?.map((file, index) => <DiffBlock key={index} file={file} />)}
          </div>
          {editAnalysis?.unparseable && editAnalysis.rawFallback ? (
            <pre className="na-sheet-code">{editAnalysis.rawFallback}</pre>
          ) : null}
        </>
      ) : parsed.mode === "command" ? (
        <>
          {parsed.commandText ? <pre className="na-sheet-code">{parsed.commandText}</pre> : null}
        </>
      ) : parsed.mode === "fields" ? (
        parsed.fieldRows.length > 0 ? (
          <dl className="na-sheet-kv">
            {parsed.fieldRows.map((row, idx) => (
              <div key={idx} className="na-sheet-kv-row">
                <dt>{row.label}：</dt>
                <dd>{row.value}</dd>
              </div>
            ))}
          </dl>
        ) : null
      ) : parsed.rawText ? (
        <pre className="na-sheet-code">{parsed.rawText}</pre>
      ) : null}

      {(parsed.cwd || parsed.metaLines.length > 0) && (parsed.mode !== "fields" || hasStructuredEdits) ? (
        <div className="na-sheet-meta">
          {parsed.cwd ? (
            parsed.cwd.short !== parsed.cwd.full ? (
              <button
                type="button"
                className="na-sheet-cwd-btn"
                aria-expanded={cwdExpanded}
                onClick={() => setCwdExpanded((open) => !open)}
              >
                {cwdExpanded
                  ? <ChevronDown size={13} className="na-sheet-disclosure-chevron" aria-hidden="true" />
                  : <ChevronRight size={13} className="na-sheet-disclosure-chevron" aria-hidden="true" />}
                <span>目录 {cwdExpanded ? parsed.cwd.full : parsed.cwd.short}</span>
              </button>
            ) : (
              <div className="na-sheet-meta-line">目录 {parsed.cwd.short}</div>
            )
          ) : null}
          {parsed.metaLines.map((line, idx) => (
            <div key={idx} className="na-sheet-meta-line">{line}</div>
          ))}
        </div>
      ) : null}

      {parsed.extraPermissions.length > 0 ? (
        <div className="na-sheet-extra-perms" role="note">
          {parsed.extraPermissions.map((line, idx) => (
            <div key={idx} className="na-sheet-extra-perm-line">{line}</div>
          ))}
        </div>
      ) : null}

      {parsed.result === "none" ? (
        <div className="na-sheet-trunc-note" role="status">没有收到具体内容，请到电脑上确认</div>
      ) : parsed.result === "partial" ? (
        <div className="na-sheet-trunc-note" role="status">
          {parsed.editAnalysis?.unparseable && !parsed.isTruncated && !parsed.isSlimmed
            ? "部分改动无法解析，已附原文"
            : "内容太长，这里只显示了开头"}
        </div>
      ) : null}

      {parsed.unknownFieldsRaw ? (
        <div className="na-sheet-other-params">
          <button
            type="button"
            className="na-sheet-other-params-btn"
            aria-expanded={otherParamsOpen}
            onClick={() => setOtherParamsOpen((open) => !open)}
          >
            {otherParamsOpen
              ? <ChevronDown size={13} className="na-sheet-disclosure-chevron" aria-hidden="true" />
              : <ChevronRight size={13} className="na-sheet-disclosure-chevron" aria-hidden="true" />}
            <span>其他参数</span>
          </button>
          {otherParamsOpen ? (
            <pre className="na-sheet-other-params-raw">{parsed.unknownFieldsRaw}</pre>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

// A floating conversation unmounts on collapse or switch. Key drafts by the
// live request, so a resolved or replaced card cannot transfer answers to a new one.
const drafts = new WeakMap<RequestRecord, { selection: Selection; other: OtherAnswers; index: number }>();

/** A single choice shows its pick this long before the next question slides in. */
const ADVANCE_MS = 420;
const SLIDE_MS = 360;
const SLIDE_EASE = "cubic-bezier(0.22, 1, 0.36, 1)";
/** Space between the leaving and the arriving question while they slide. */
const SLIDE_GAP = 24;
const canSlide = () => typeof HTMLElement !== "undefined" && typeof HTMLElement.prototype.animate === "function" && !prefersReducedMotion();

function answerErrorText(cause: unknown): string {
  // Core answers a request it no longer holds with not_found
  if (cause instanceof CliApiError && cause.code === "not_found") return "请求已处理或已过期";
  return cliErrorText(cause);
}

function toolVerb(tool: string): string {
  const name = tool.trim().toLowerCase();
  if (/^(bash|shell|exec|terminal|command|run_command|device\.exec)/.test(name)) return "请求执行";
  if (/^(edit|write|multiedit|patch|replace|create|edit_file|write_file)/.test(name)) return "修改文件";
  if (/^(read|view|cat|ls|list|glob|file_read|read_file)/.test(name)) return "读取文件";
  return "请求操作";
}

/** The change a file-editing permission would make, read from the request's own arguments (§11).
 * Undefined when the arguments were clipped mid-way or the tool does not edit files. */
function permissionDiffs(tool: string, detail: string | undefined): DiffFile[] | undefined {
  const edits = detail ? toolEdits(tool, detail) : undefined;
  const files = edits?.flatMap(edit => edit.patch ? parsePatch(edit.patch) : edit.after !== undefined ? [diffFile(edit.path, edit.before ?? "", edit.after)] : []);
  return files?.length ? files : undefined;
}

/** Enter belongs to a focused text field or control; a focused choice lets it through to the card. */
function ownsEnter(target: EventTarget | null) {
  if (!(target instanceof HTMLElement)) return false;
  if (target instanceof HTMLInputElement) return target.type !== "radio" && target.type !== "checkbox";
  return target.isContentEditable || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || !!target.closest("button, a, [role='button'], summary");
}

/** While the card is the open dialog, Enter takes its primary action and Esc backs out. */
function useDialogKeys(enabled: boolean, card: RefObject<HTMLElement | null>, primary: (() => void) | undefined, escape: (() => void) | undefined) {
  const allowKey = useApprovalKeyGuard(enabled);
  useEffect(() => {
    if (!enabled) return;
    const key = (event: KeyboardEvent) => {
      if (event.isComposing || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
      if ((event.key !== "Enter" && event.key !== "Escape") || !allowKey(event) || !canHandleApprovalKey(card.current, event)) return;
      if (event.key === "Escape" && escape) { event.preventDefault(); escape(); }
      else if (event.key === "Enter" && !event.shiftKey && primary && !ownsEnter(event.target)) { event.preventDefault(); primary(); }
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  });
}

interface DetailSheetState {
  title: string;
  text: string;
  description?: string;
  mono?: boolean;
  pickLabel?: string;
}

/** Detects whether clamped text overflows its container (with length fallback in non-layout test DOMs). */
function useTruncated(text: string, description: string | undefined, threshold: number) {
  const labelRef = useRef<HTMLSpanElement>(null);
  const descRef = useRef<HTMLElement>(null);
  const fallback = text.length > threshold || Boolean(description && description.length > threshold);
  const [overflows, setOverflows] = useState(fallback);

  useLayoutEffect(() => {
    const measure = () => {
      const l = labelRef.current;
      const d = descRef.current;
      if (l && l.clientHeight > 0) {
        const labelClipped = l.scrollHeight > l.clientHeight + 1;
        const descClipped = Boolean(d && d.clientHeight > 0 && d.scrollHeight > d.clientHeight + 1);
        setOverflows(labelClipped || descClipped);
        return;
      }
      setOverflows(fallback);
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    if (labelRef.current) ro.observe(labelRef.current);
    if (descRef.current) ro.observe(descRef.current);
    return () => ro.disconnect();
  }, [text, description, fallback]);

  return { labelRef, descRef, overflows };
}

/** A round dot for one choice, a square tick for several. */
function ChoiceMark({ multi }: { multi: boolean }) {
  return (
    <span className="na-island-mark" data-multi={multi ? "1" : "0"} aria-hidden="true">
      {multi ? <Check size={11} strokeWidth={3}/> : <i/>}
    </span>
  );
}

function OptionChoiceRow({
  option,
  index,
  name,
  checked,
  multi,
  disabled,
  onSelect,
  onInspect,
}: {
  option: CliRequestQuestion["options"][number];
  index: number;
  name: string;
  checked: boolean;
  multi: boolean;
  disabled: boolean;
  onSelect(): void;
  onInspect(opener: HTMLButtonElement): void;
}) {
  const { labelRef, descRef, overflows } = useTruncated(option.label, option.description, 32);

  return (
    <div className="na-island-opt-row" data-checked={checked ? "1" : "0"}>
      <label className="cli-choice na-island-opt" data-checked={checked ? "1" : "0"} data-multi={multi ? "1" : "0"}>
        <input
          type={multi ? "checkbox" : "radio"}
          className="na-sr"
          name={name}
          checked={checked}
          disabled={disabled}
          onChange={onSelect}
        />
        <ChoiceMark multi={multi}/>
        <span className="na-island-opt-copy">
          <span ref={labelRef} className="na-island-opt-label" title={option.label}>{option.label}</span>
          {option.description ? <small ref={descRef} title={option.description}>{option.description}</small> : null}
        </span>
      </label>
      {overflows ? (
        <button
          type="button"
          className="na-island-detail-btn"
          aria-label={`查看第 ${index + 1} 个选项详情`}
          {...approvalButton(disabled)}
          onClick={(event) => onInspect(event.currentTarget)}
        >
          详情
        </button>
      ) : null}
    </div>
  );
}

/** One question: its options, then a free answer as the last row. */
function AskQuestion({
  entry,
  name,
  chosen,
  otherText,
  allowOther,
  disabled,
  live,
  onPick,
  onOther,
  onInspect,
  onTextEnter,
}: {
  entry: CliRequestQuestion;
  name: string;
  chosen: readonly string[];
  otherText: string;
  allowOther: boolean;
  disabled: boolean;
  /** false for the copy that slides away: no focus grabbing */
  live: boolean;
  onPick(label: string): void;
  onOther(text: string): void;
  onInspect(option: CliRequestQuestion["options"][number], opener: HTMLButtonElement): void;
  onTextEnter(event: ReactKeyboardEvent<HTMLInputElement>): void;
}) {
  const multi = entry.multiSelect === true;
  const list = useRef<HTMLDivElement>(null);
  const lens = useRef<HTMLSpanElement>(null);
  useHoverLens(list, lens, ".na-island-opt-row");
  const otherOn = chosen.includes(OTHER_CHOICE) && otherText.trim().length > 0;
  return (
    <fieldset className="cli-ask na-island-q" aria-disabled={disabled}>
      <legend className="na-island-q-head">
        <span className="na-island-q-title">
          <span className="na-island-q-text" title={entry.question}>{entry.question}</span>
        </span>
        {entry.optional || multi ? (
          <span className="na-island-q-meta">
            {entry.optional ? <small className="na-island-q-hint">可选</small> : null}
            {multi ? <small className="na-island-q-hint">可多选</small> : null}
          </span>
        ) : null}
      </legend>

      {entry.options.length > 0 ? (
        <div ref={list} className="na-ask-options">
          <span ref={lens} className="hover-lens" aria-hidden="true"/>
          {entry.options.map((option, optIndex) => (
            <OptionChoiceRow
              key={option.label}
              option={option}
              index={optIndex}
              name={name}
              checked={chosen.includes(option.label)}
              multi={multi}
              disabled={disabled}
              onSelect={() => onPick(option.label)}
              onInspect={(opener) => onInspect(option, opener)}
            />
          ))}
          {allowOther ? (
            <label className="na-island-opt-row na-ask-other" data-checked={otherOn ? "1" : "0"}>
              <ChoiceMark multi={multi}/>
              <input
                type="text"
                className="na-island-other-input" readOnly={disabled}
                aria-label={`${entry.question} 其他内容`}
                placeholder={multi ? "补充其他…" : "其他答案…"}
                value={otherText}
                onChange={(event) => onOther(event.target.value)}
                onKeyDown={onTextEnter}
              />
            </label>
          ) : null}
        </div>
      ) : (
        <input
          type="text"
          autoFocus={live}
          className="na-island-other-input na-ask-free" readOnly={disabled}
          aria-label={entry.question}
          placeholder={entry.optional ? "输入回复（可选）…" : "输入回复…"}
          value={otherText}
          onChange={(event) => onOther(event.target.value)}
          onKeyDown={onTextEnter}
        />
      )}
    </fieldset>
  );
}

export function RequestCard({
  record,
  now,
  onAnswer,
  queueCount = 1,
  keepDraft,
  minimized = false,
  onMinimize,
  onExpand,
  onRetry,
  onDismiss,
  sheetContext,
}: RequestCardProps) {
  const phone = usePhoneWidth();
  const { view } = record;
  const state = cardState(record, now);
  const pending = state === "pending";
  const question = view.kind === "question";
  const message = view.kind === "permission" && view.tool === MESSAGE_CONFIRM_TOOL;
  const toolLabel = message ? MESSAGE_CONFIRM_TITLE : view.tool;
  const permissionTitle = message ? MESSAGE_CONFIRM_TITLE : `${view.tool} · ${toolVerb(view.tool)}`;
  const secret = (view.kind === "secret-fill" || view.kind === "secret-reveal") && !!view.secret;
  const sheetVisible = sheetContext?.paneVisible !== false && pending && !minimized && (!secret || !!sheetContext?.fullViewport);
  const saved = keepDraft && pending && question ? drafts.get(record) : undefined;
  const [selection, setSelection] = useState<Selection>(saved?.selection ?? {});
  const [other, setOther] = useState<OtherAnswers>(saved?.other ?? {});
  const [stepState, setStepState] = useState<{ id: string; index: number }>({ id: view.id, index: saved?.index ?? 0 });
  const [busy, setBusy] = useState<CliAnswerDecision | "always" | null>(null);
  const [error, setError] = useState("");
  const [guidanceFailed, setGuidanceFailed] = useState(false);
  const [detail, setDetail] = useState<DetailSheetState | null>(null);
  const [customOpen, setCustomOpen] = useState(false);
  const [moreOpen, setMoreOpen] = useState(false);
  const moreWrapRef = useRef<HTMLDivElement>(null);
  const moreBtnRef = useRef<HTMLButtonElement>(null);
  const advanceTimer = useRef<number | undefined>(undefined);
  const viewportRef = useRef<HTMLDivElement>(null);
  const outRef = useRef<HTMLDivElement>(null);
  const inRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (keepDraft && pending && question) drafts.set(record, { selection, other, index: stepState.index });
  }, [record, keepDraft, pending, question, selection, other, stepState.index]);

  useEffect(() => {
    setDetail(null);
    setCustomOpen(false);
    setMoreOpen(false);
    setGuidanceFailed(false);
    setError("");
  }, [view.id, stepState.index]);

  useEffect(() => {
    if (!sheetVisible || !moreOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      if (moreWrapRef.current && event.target instanceof Node && !moreWrapRef.current.contains(event.target)) {
        setMoreOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing) {
        event.preventDefault();
        event.stopPropagation();
        setMoreOpen(false);
        moreBtnRef.current?.focus({ preventScroll: true });
      }
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [moreOpen, sheetVisible]);

  useEffect(() => () => window.clearTimeout(advanceTimer.current), []);

  const questions = view.questions ?? [];
  const multiQ = question && questions.length > 1;
  const rawStep = stepState.id === view.id ? stepState.index : 0;
  const currentStep = Math.min(rawStep, Math.max(0, questions.length - 1));
  const setStep = (next: number | ((current: number) => number)) => {
    setStepState((prev) => {
      const base = prev.id === view.id ? prev.index : 0;
      const value = typeof next === "function" ? next(base) : next;
      return { id: view.id, index: Math.max(0, Math.min(value, Math.max(0, questions.length - 1))) };
    });
  };
  const goTo = (next: number) => {
    window.clearTimeout(advanceTimer.current);
    setStep(next);
  };

  // The question on screen trails the step by one slide: the old one stays as an inert copy while it leaves.
  const [shown, setShown] = useState({ step: currentStep, from: undefined as number | undefined, back: false, serial: 0 });
  if (shown.step !== currentStep) {
    setShown({ step: currentStep, from: canSlide() && !minimized ? shown.step : undefined, back: currentStep < shown.step, serial: shown.serial + 1 });
  }
  useLayoutEffect(() => {
    if (shown.from === undefined) return;
    const viewport = viewportRef.current, out = outRef.current, incoming = inRef.current;
    const animations: Animation[] = [];
    if (viewport && out && incoming) {
      const outHeight = out.offsetHeight, inHeight = incoming.offsetHeight;
      // Forward, the stack moves up past the old question; back, down past the new one.
      const shift = shown.back ? -(inHeight + SLIDE_GAP) : outHeight + SLIDE_GAP;
      const timing = { duration: SLIDE_MS, easing: SLIDE_EASE };
      animations.push(
        viewport.animate([{ height: `${outHeight}px` }, { height: `${inHeight}px` }], timing),
        out.animate([{ transform: "translateY(0)", opacity: 1 }, { transform: `translateY(${-shift}px)`, opacity: 0 }], { ...timing, fill: "forwards" }),
        incoming.animate([{ transform: `translateY(${shift}px)`, opacity: 0 }, { transform: "translateY(0)", opacity: 1 }], timing),
      );
    }
    const serial = shown.serial;
    const timer = window.setTimeout(() => setShown((current) => (current.serial === serial ? { ...current, from: undefined } : current)), SLIDE_MS);
    return () => {
      window.clearTimeout(timer);
      // Cancelling rejects `finished`; nothing waits on it, so the rejection is expected and dropped.
      for (const animation of animations) { animation.finished.catch(() => {}); animation.cancel(); }
    };
  }, [shown.serial, shown.from, shown.back]);

  const run = async (decision: CliAnswerDecision, always = false, overrideAnswers?: Record<string, string>) => {
    if (busy || sheetContext?.locked || guidanceFailed) return;
    if (message) {
      if (always || overrideAnswers || (decision !== "allow" && decision !== "deny")) return;
      if (decision === "allow" && !canAllowPermission) return;
    }
    window.clearTimeout(advanceTimer.current);
    setBusy(always ? "always" : decision);
    setError("");
    try {
      const result = await onAnswer(
        view.id,
        decision,
        overrideAnswers ?? (question && decision === "allow" && view.questions ? answersFor(view.questions, selection, other) : undefined),
        always || undefined,
      );
      if (
        (decision === "discuss" || decision === "skip")
        && result
        && typeof result === "object"
        && (result as { outcome?: unknown }).outcome === "unknown"
      ) {
        setGuidanceFailed(true);
        setError(GUIDANCE_UNCERTAIN_TEXT);
      }
    } catch (cause) {
      const isGuidance = decision === "discuss" || decision === "skip";
      if (isGuidance && cause instanceof CliApiError && cause.code === "unknown") {
        setGuidanceFailed(true);
        setError(GUIDANCE_UNCERTAIN_TEXT);
      } else if (isGuidance && record.closed && isGuidanceUncertainError(cause)) {
        setGuidanceFailed(true);
        setError(GUIDANCE_UNCERTAIN_TEXT);
      } else {
        setError(answerErrorText(cause));
      }
    } finally {
      setBusy(null);
    }
  };

  const pick = (index: number, item: CliRequestQuestion, label: string) => {
    const multi = item.multiSelect === true;
    setSelection((current) => toggleChoice(current, index, label, multi));
    if (multi) return;
    // One choice replaces a typed answer, then moves on once the pick has been seen.
    setOther((current) => (current[index] ? { ...current, [index]: "" } : current));
    if (multiQ && index < questions.length - 1) {
      window.clearTimeout(advanceTimer.current);
      advanceTimer.current = window.setTimeout(() => setStep((current) => (current === index ? index + 1 : current)), ADVANCE_MS);
    }
  };

  const typeOther = (index: number, item: CliRequestQuestion, text: string) => {
    setOther((current) => ({ ...current, [index]: text }));
    if (!item.options.length) return;
    const multi = item.multiSelect === true;
    const wanted = text.trim().length > 0;
    setSelection((current) => {
      const chosen = current[index] ?? [];
      const has = chosen.includes(OTHER_CHOICE);
      if (multi) return wanted === has ? current : { ...current, [index]: wanted ? [...chosen, OTHER_CHOICE] : chosen.filter((label) => label !== OTHER_CHOICE) };
      // Typing replaces the single pick; clearing the text leaves nothing picked.
      if (wanted) return has && chosen.length === 1 ? current : { ...current, [index]: [OTHER_CHOICE] };
      return has ? { ...current, [index]: [] } : current;
    });
  };

  const entry = questions[currentStep];
  const isFirst = currentStep === 0;
  const isLast = currentStep >= questions.length - 1;
  const complete = !question || answersComplete(questions, selection, other);
  const currentAnswered = entry ? questionAnswered(entry, currentStep, selection, other) : false;
  const canAdvance = currentAnswered || entry?.optional === true;
  const requestEngine = parseCliKey(view.key)?.engine;
  const parsedDetail = !question ? parsePermissionDetail(view.tool, view.summary, view.detail, requestEngine) : null;
  const permResult = parsedDetail?.result ?? "full";
  const outsideSession = Boolean(sheetContext?.fullViewport);
  const canAllowPermission = outsideSession || message ? permResult === "full" : permResult !== "none";
  const canAlwaysPermission = !outsideSession && !question && !message && view.always === true && permResult === "full";
  // A message needs an explicit choice, never an Enter meant for the composer.
  const primary = !pending || secret || message || guidanceFailed ? undefined
    : !question ? (canAllowPermission ? () => void run("allow") : undefined)
    : multiQ && !isLast ? (canAdvance ? () => goTo(currentStep + 1) : undefined)
    : complete ? () => void run("allow") : undefined;
  const cardRef = useRef<HTMLElement>(null);
  const [overlayTop, setOverlayTop] = useState<number>();
  const modalOpen = sheetVisible && !secret;
  useLayoutEffect(() => {
    if (!modalOpen) { setOverlayTop(undefined); return; }
    const head = cardRef.current?.closest(".cli-pane")?.querySelector<HTMLElement>(":scope > .cli-pane-head");
    if (!head) { setOverlayTop(undefined); return; }
    const measure = () => {
      const bottom = Math.ceil(head.getBoundingClientRect().bottom);
      setOverlayTop(bottom > 0 ? bottom : undefined);
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(head);
    window.addEventListener("resize", measure);
    window.visualViewport?.addEventListener("resize", measure);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", measure);
      window.visualViewport?.removeEventListener("resize", measure);
    };
  }, [modalOpen, question]);
  // Closing the full text hands the focus back: left on <body>, the next Enter would approve the request.
  const detailRef = useRef<HTMLDivElement>(null);
  const detailOpener = useRef<HTMLElement | null>(null);
  const openDetail = (opener: HTMLButtonElement, next: DetailSheetState) => {
    detailOpener.current = opener;
    setDetail(next);
  };
  useModalFocus(sheetVisible && !!detail, detailRef);
  useLayoutEffect(() => {
    if (detail) return;
    if (sheetVisible) detailOpener.current?.focus({ preventScroll: true });
    detailOpener.current = null;
  }, [detail, sheetVisible]);
  const dismissSheet = sheetContext?.onClose ?? onMinimize;
  const swipe = useSheetSwipeDown(phone ? dismissSheet : undefined);
  useEffect(() => {
    if (!phone || !sheetVisible || !dismissSheet) return;
    return addBackStep(() => {
      if (moreOpen) { setMoreOpen(false); return true; }
      if (detail) { setDetail(null); return true; }
      dismissSheet();
      return true;
    });
  }, [phone, sheetVisible, dismissSheet, detail, moreOpen]);

  useDialogKeys(sheetVisible && (!!detail || (!secret && !!dismissSheet)), detail ? detailRef : cardRef,
    detail ? undefined : primary, detail ? () => setDetail(null) : moreOpen ? () => setMoreOpen(false) : dismissSheet);

  if (secret && view.secret) {
    if (phone && sheetContext?.fullViewport) {
      return (
        <div
          className="na-request-modal-overlay"
          data-full-viewport="1"
          onClick={(event) => {
            if (event.target === event.currentTarget && dismissSheet) dismissSheet();
          }}
        >
          <article
            ref={cardRef}
            className="cli-request na-island is-secret is-modal na-ask is-mobile-sheet"
            role="dialog"
            aria-modal="true"
            aria-label={view.summary || "密钥卡片"}
            style={swipe.sheetStyle}
          >
            <div className="na-sheet-drag" {...swipe.dragHandlers}>
              <span className="na-request-grabber" aria-hidden="true" />
              <div className="na-sheet-who">
                <span className="na-sheet-avatar" aria-hidden="true">
                  <PlushTabMark variant="agent" size={34} />
                </span>
                <div className="na-sheet-who-copy">
                  <strong>{sheetContext.who}</strong>
                  {sheetContext.meta ? <small>{sheetContext.meta}</small> : null}
                </div>
                {sheetContext.remainingLabel ? <em className="na-sheet-more">{sheetContext.remainingLabel}</em> : null}
              </div>
            </div>
            <div className="na-sheet-secret-body">
              <SecretCard card={view.secret} compact />
            </div>
            <div className="na-sheet-links">
              {sheetContext.onSnooze ? <button type="button" onClick={sheetContext.onSnooze}>稍后</button> : null}
              {sheetContext.onOpenSession ? <button type="button" onClick={sheetContext.onOpenSession}>打开会话</button> : null}
            </div>
          </article>
        </div>
      );
    }
    return (
      <article className="cli-request na-island is-secret" data-kind={view.kind} data-state={state} aria-label={view.summary || "密钥卡片"}>
        <SecretCard card={view.secret} compact />
      </article>
    );
  }

  if (state === "expired" && onRetry) {
    const title = question ? (view.questions?.map((item) => item.question).join(" / ") || view.summary || "Agent 的提问") : permissionTitle;
    return (
      <article className="cli-request na-island is-lapsed" data-kind={view.kind} data-state={state}
        aria-label={question ? "已过期的提问" : `${toolLabel} 的权限请求已过期`}>
        <div className="lapsed-strip"><Clock3 size={13} aria-hidden="true"/>已过期 · Agent 没等到你的回复</div>
        <div className="lapsed-body">
          <strong>{title}</strong>
          {!question && view.summary ? <code>{view.summary}</code> : null}
        </div>
        <div className="lapsed-foot">
          {onDismiss ? <button type="button" className="lapsed-dismiss" onClick={onDismiss}>忽略</button> : null}
          <button type="button" className="lapsed-retry" onClick={onRetry}><RotateCcw size={13} aria-hidden="true"/>让它重试</button>
        </div>
      </article>
    );
  }

  if (!pending) {
    const tone = state === "denied" ? "deny" : state === "allowed" || state === "always" || state === "answered" || state === "delivered" ? "ok" : "idle";
    const resolvedLabel = question ? (view.questions?.map((item) => item.question).join(" / ") || view.summary || "提问") : toolLabel;
    return (
      <article
        className="cli-request na-island is-resolved"
        data-kind={view.kind}
        data-state={state}
        data-tone={tone}
        aria-label={question ? "Agent 的提问" : `${toolLabel} 的权限请求`}
      >
        <span className="na-island-dot" aria-hidden="true">
          {tone === "ok" ? <Check size={11} strokeWidth={3}/> : tone === "deny" ? <X size={11} strokeWidth={3}/> : null}
        </span>
        <strong className="na-island-resolved-name">{resolvedLabel}</strong>
        <span className="na-island-resolved-state">· {CARD_STATE_TEXT[state]}</span>
      </article>
    );
  }

  const showQueue = queueCount > 1;

  if (minimized && onExpand) {
    const summaryLabel = question
      ? `Agent 提问${multiQ ? ` (${currentStep + 1}/${questions.length})` : ""}：${entry?.question || view.summary || "等你回复"}`
      : `待审批 · ${message ? toolLabel : `${view.tool} ${toolVerb(view.tool)}`}${view.summary ? `：${view.summary}` : ""}`;
    return (
      <button
        type="button"
        className="na-request-minimized-pill"
        aria-label={`展开待处理请求：${summaryLabel}`}
        onClick={onExpand}
      >
        <span className="na-request-minimized-dot" aria-hidden="true" />
        <span className="na-request-minimized-copy">{summaryLabel}</span>
        {showQueue ? <span className="na-island-queue-badge">待审 1 / {queueCount}</span> : null}
        <span className="na-request-minimized-cta">去处理</span>
      </button>
    );
  }

  const collapse = onMinimize ? (
    <button type="button" className="na-request-collapse-btn" aria-label="收起" title="收起" onClick={onMinimize}>
      <ChevronDown size={17} aria-hidden="true"/>
    </button>
  ) : null;

  const overlayStyle = overlayTop ? ({ "--na-request-overlay-top": `${overlayTop}px` } as CSSProperties) : undefined;
  const isTerminalPrompt = view.tool === "TerminalPrompt";
  const isSingleInstant = phone && question && !multiQ && !isTerminalPrompt && Boolean(entry) && entry!.multiSelect !== true && entry!.options.length > 0;
  const locked = Boolean(sheetContext?.locked);
  const retryNotice = sheetContext?.retryWaiting && (
    <div className="na-sheet-status-box" role="alert">
      暂时无法读取完整内容 <button type="button" className="text-button" onClick={sheetContext.retryWaiting}>重试</button>
    </div>
  );

  const detailModal = detail ? (
    <div
      className="na-request-detail-overlay"
      data-full-viewport={outsideSession ? "1" : undefined}
      style={outsideSession ? undefined : overlayStyle}
      onClick={(event) => {
        if (event.target === event.currentTarget) setDetail(null);
      }}
    >
      <div className="na-request-detail-card" role="dialog" aria-modal="true" aria-label={detail.title} tabIndex={-1} ref={detailRef}>
        <div className="na-request-detail-head">
          <strong>{detail.title}</strong>
          <button
            type="button"
            className="na-request-detail-close"
            aria-label="关闭详情"
            onClick={() => setDetail(null)}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>
        <div className="na-request-detail-body">
          {detail.mono ? (
            <pre className="na-request-detail-code">{detail.text}</pre>
          ) : (
            <>
              <div>{detail.text}</div>
              {detail.description ? <p className="na-request-detail-desc">{detail.description}</p> : null}
            </>
          )}
        </div>
        {detail.pickLabel ? (
          <div className="na-request-detail-foot">
            <ConversationActionButton
              {...approvalButton(!!busy || locked)}
              onClick={() => {
                const label = detail.pickLabel!;
                setDetail(null);
                if (!entry) return;
                if (isSingleInstant) {
                  void run("allow", false, { [entry.question]: label });
                } else {
                  pick(currentStep, entry, label);
                }
              }}
            >
              选择此项
            </ConversationActionButton>
          </div>
        ) : null}
      </div>
    </div>
  ) : null;

  const secondaryActions = message ? null : <>
    <ConversationActionButton tone="dark" {...approvalButton(!!busy || locked)} onClick={() => void run("discuss")}>先聊两句</ConversationActionButton>
    {question && <ConversationActionButton tone="dark" title="跳过，按你的判断继续" {...approvalButton(!!busy || locked)} onClick={() => void run("skip")}>跳过</ConversationActionButton>}
  </>;

  const remainingText = sheetContext?.remainingLabel ?? (showQueue ? `还有 ${queueCount - 1} 件` : "");

  if (!question) {
    const diffs = message ? undefined : permissionDiffs(view.tool, view.detail);

    if (phone && parsedDetail) {
      const heading = message ? MESSAGE_CONFIRM_TITLE : sheetContext?.heading ?? formatAgentSheetTitle(
        { kind: "request", requestKind: "permission", tool: view.tool, text: view.summary },
        view,
      );
      const whoName = sheetContext?.who || (message ? "Agent 会话" : view.tool);
      return (
        <>
          <div
            className="na-request-modal-overlay"
            data-full-viewport={outsideSession ? "1" : undefined}
            style={outsideSession ? undefined : overlayStyle}
            inert={Boolean(detail)}
            onClick={(event) => {
              if (event.target === event.currentTarget && dismissSheet) dismissSheet();
            }}
          >
            <article
              ref={cardRef}
              data-approval-key={dismissSheet && !detail ? "" : undefined}
              className={`cli-request na-island is-permission is-modal na-ask is-mobile-sheet${locked ? " is-locked" : ""}`}
              role="dialog"
              aria-modal="true"
              data-kind={view.kind}
              data-state={state}
              aria-label={`${toolLabel} 的权限请求`}
              style={swipe.sheetStyle}
            >
              <div className="na-sheet-drag" {...swipe.dragHandlers}>
                <span className="na-request-grabber" aria-hidden="true" />
                <div className="na-sheet-who">
                  <span className="na-sheet-avatar" aria-hidden="true">
                    <PlushTabMark variant="agent" size={34} />
                  </span>
                  <div className="na-sheet-who-copy">
                    <strong>{whoName}</strong>
                    {sheetContext?.meta ? <small>{sheetContext.meta}</small> : null}
                  </div>
                  {remainingText ? <em className="na-sheet-more">{remainingText}</em> : null}
                </div>
              </div>

              <div className="na-sheet-body">
                <h2 className="na-sheet-title">{heading}</h2>
                <PermissionDetailBody parsed={parsedDetail} diffs={diffs} resetKey={view.id} />
                {view.reviewReason ? <small className="na-sheet-note">转人工：{view.reviewReason}</small> : null}
                {retryNotice}
                {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
              </div>

              {guidanceFailed ? (
                <div className="na-sheet-single">
                  <button
                    type="button"
                    className="na-sheet-act is-yes"
                    onClick={sheetContext?.onOpenSession ?? dismissSheet}
                  >
                    {sheetContext?.onOpenSession ? "打开会话" : "关闭"}
                  </button>
                </div>
              ) : !canAllowPermission ? (
                <>
                  {outsideSession && sheetContext?.onOpenSession ? (
                    <div className="na-sheet-two">
                      <button
                        type="button"
                        className="na-sheet-act is-no"
                        {...approvalButton(!!busy || locked)}
                        onClick={() => void run("deny")}
                      >
                        {busy === "deny" ? "拒绝中…" : "拒绝"}
                      </button>
                      <button
                        type="button"
                        className="na-sheet-act is-yes"
                        {...approvalButton(!!busy)}
                        onClick={sheetContext.onOpenSession}
                      >
                        打开会话
                      </button>
                    </div>
                  ) : (
                    <div className="na-sheet-single">
                      <button
                        type="button"
                        className="na-sheet-act is-no"
                        {...approvalButton(!!busy || locked)}
                        onClick={() => void run("deny")}
                      >
                        {busy === "deny" ? "拒绝中…" : "拒绝"}
                      </button>
                    </div>
                  )}

                  <div className="na-sheet-links">
                    {sheetContext?.onSnooze ? (
                      <button type="button" {...approvalButton(!!busy)} onClick={sheetContext.onSnooze}>稍后</button>
                    ) : null}
                    {!message && <button type="button" {...approvalButton(!!busy || locked)} onClick={() => void run("discuss")}>先聊两句</button>}
                  </div>
                </>
              ) : (
                <>
                  <div className="na-sheet-two">
                    <button
                      type="button"
                      className="na-sheet-act is-no"
                      {...approvalButton(!!busy || locked)}
                      onClick={() => void run("deny")}
                    >
                      {busy === "deny" ? "拒绝中…" : "拒绝"}
                    </button>
                    <button
                      type="button"
                      className="na-sheet-act is-yes"
                      {...approvalButton(!!busy || locked)}
                      onClick={() => void run("allow")}
                    >
                      {busy === "allow" ? "允许中…" : message ? "同意发送" : "允许一次"}
                    </button>
                  </div>

                  <div className="na-sheet-links">
                    {sheetContext?.onSnooze ? (
                      <button type="button" {...approvalButton(!!busy)} onClick={sheetContext.onSnooze}>稍后</button>
                    ) : null}
                    {sheetContext?.onOpenSession ? (
                      <button type="button" onClick={sheetContext.onOpenSession}>打开会话</button>
                    ) : null}
                    {!message && <button type="button" {...approvalButton(!!busy || locked)} onClick={() => void run("discuss")}>先聊两句</button>}
                    {canAlwaysPermission ? (
                      <button
                        type="button"
                        {...approvalButton(!!busy || locked)}
                        onClick={() => void run("allow", true)}
                      >
                        {busy === "always" ? "处理中…" : "本会话都允许"}
                      </button>
                    ) : null}
                  </div>
                </>
              )}
            </article>
          </div>
          {detailModal}
        </>
      );
    }

    return (
      <>
        <div
          className="na-request-modal-overlay"
          style={overlayStyle}
          inert={Boolean(detail)}
          onClick={(event) => {
            if (event.target === event.currentTarget && onMinimize) onMinimize();
          }}
        >
          <article
            ref={cardRef}
            data-approval-key={onMinimize && !detail ? "" : undefined}
            className="cli-request na-island is-permission is-modal na-ask"
            role="dialog"
            aria-modal="true"
            data-kind={view.kind}
            data-state={state}
            aria-label={`${toolLabel} 的权限请求`}
          >
            <span className="na-request-grabber" aria-hidden="true" />
            <div className="na-request-modal-head">
              <div className="na-request-modal-head-left">
                <span className="na-island-q-tag">权限审批</span>
                <span className="na-request-modal-title">{permissionTitle}</span>
                {showQueue ? <span className="na-island-queue-badge">待审 1 / {queueCount}</span> : null}
              </div>
              {collapse}
            </div>

            <div className="na-request-modal-body">
              {parsedDetail ? <PermissionDetailBody parsed={parsedDetail} diffs={diffs} resetKey={view.id} /> : null}
              {view.reviewReason ? <small>转人工：{view.reviewReason}</small> : null}
              {retryNotice}
              {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
            </div>

            <div className="na-request-modal-foot">
              <span className="na-request-modal-foot-hint">{message ? "仅限本条消息" : "授权前不会执行"}</span>
              <div className="cli-request-actions na-island-pill">
                {secondaryActions}
                <ConversationActionButton tone="dark" {...approvalButton(!!busy || locked)} onClick={() => void run("deny")}>
                  {busy === "deny" ? "拒绝中…" : "拒绝"}
                </ConversationActionButton>
                {canAlwaysPermission ? (
                  <ConversationActionButton
                    {...approvalButton(!!busy || locked)}
                    aria-label="本会话总是允许"
                    title="本会话总是允许"
                    data-secondary=""
                    onClick={() => void run("allow", true)}
                  >
                    {busy === "always" ? "处理中…" : "总是"}
                  </ConversationActionButton>
                ) : null}
                {canAllowPermission ? (
                  <ConversationActionButton {...approvalButton(!!busy || locked)} data-key={onMinimize && !message ? "↩" : undefined} onClick={() => void run("allow")}>
                    {busy === "allow" ? "允许中…" : message ? "同意发送" : "允许"}
                  </ConversationActionButton>
                ) : null}
              </div>
            </div>
          </article>
        </div>
        {detailModal}
      </>
    );
  }

  const onTextEnter = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing || busy || detail || !canHandleApprovalKey(cardRef.current, event.nativeEvent)) return;
    event.preventDefault();
    primary?.();
  };

  const renderQuestion = (index: number, live: boolean) => {
    const item = questions[index];
    if (!item) return null;
    return (
      <AskQuestion
        entry={item}
        name={`${view.id}:${index}`}
        chosen={selection[index] ?? []}
        otherText={other[index] ?? ""}
        allowOther={view.tool !== "TerminalPrompt" && item.allowOther !== false}
        disabled={!!busy}
        live={live}
        onPick={(label) => pick(index, item, label)}
        onOther={(text) => typeOther(index, item, text)}
        onInspect={(option, opener) => openDetail(opener, { title: "选项完整内容", text: option.label, description: option.description, pickLabel: option.label })}
        onTextEnter={onTextEnter}
      />
    );
  };
  const sliding = shown.from !== undefined && !!questions[shown.from];

  if (phone) {
    const allowOther = Boolean(entry && !isTerminalPrompt && entry.allowOther !== false);
    const qHeading = splitQuestionHeading(entry?.question || view.summary || "Agent 提问");
    const heading = qHeading.title || "Agent 提问";
    const whoName = sheetContext?.who || "Agent 会话";
    const customText = other[currentStep] ?? "";
    const showCustomBox = Boolean(entry && (entry.options.length === 0 || customOpen));

    return (
      <>
        <div
          className="na-request-modal-overlay"
          data-full-viewport={sheetContext?.fullViewport ? "1" : undefined}
          style={sheetContext?.fullViewport ? undefined : overlayStyle}
          inert={Boolean(detail)}
          onClick={(event) => {
            if (event.target === event.currentTarget && dismissSheet) dismissSheet();
          }}
        >
          <article
            ref={cardRef}
            data-approval-key={dismissSheet && !detail ? "" : undefined}
            className={`cli-request na-island is-question is-modal na-ask is-mobile-sheet${locked ? " is-locked" : ""}`}
            role="dialog"
            aria-modal="true"
            data-kind={view.kind}
            data-state={state}
            data-multi-q={multiQ ? "1" : undefined}
            aria-label="Agent 的提问"
            style={swipe.sheetStyle}
          >
            <div className="na-sheet-drag" {...swipe.dragHandlers}>
              <span className="na-request-grabber" aria-hidden="true" />
              <div className="na-sheet-who">
                <span className="na-sheet-avatar" aria-hidden="true">
                  <PlushTabMark variant="agent" size={34} />
                </span>
                <div className="na-sheet-who-copy">
                  <strong>{whoName}</strong>
                  {sheetContext?.meta ? <small>{sheetContext.meta}</small> : null}
                </div>
                {remainingText ? <em className="na-sheet-more">{remainingText}</em> : null}
              </div>
            </div>

            <div className="na-sheet-body">
              <div className="na-sheet-q-heading">
                <h2 className="na-sheet-title">{heading}</h2>
                {multiQ ? (
                  <div className="na-sheet-q-nav">
                    <button type="button" className="na-sheet-step-btn" aria-label="上一题" {...approvalButton(!!busy || isFirst)} onClick={() => goTo(currentStep - 1)}>
                      <ChevronUp size={15} aria-hidden="true" />
                    </button>
                    <span className="na-sheet-step-count">{currentStep + 1} / {questions.length}</span>
                    <button type="button" className="na-sheet-step-btn" aria-label="下一题" {...approvalButton(!!busy || isLast || !canAdvance)} onClick={() => goTo(currentStep + 1)}>
                      <ChevronDown size={15} aria-hidden="true" />
                    </button>
                  </div>
                ) : null}
              </div>
              {qHeading.subtitles.length > 0 ? (
                <div className="na-sheet-q-sub">
                  {qHeading.subtitles.map((line, idx) => (
                    <div key={idx} className={`na-sheet-q-subline${line.isPath ? " is-path" : ""}`}>{line.text}</div>
                  ))}
                </div>
              ) : null}

              {entry && entry.options.length > 0 ? (
                <div className="na-sheet-options">
                  {entry.options.map((option, optIndex) => {
                    const checked = (selection[currentStep] ?? []).includes(option.label);
                    return (
                      <MobileSheetOptionRow
                        key={option.label}
                        option={option}
                        index={optIndex}
                        checked={checked}
                        multi={entry.multiSelect === true}
                        showMark={!isSingleInstant}
                        disabled={!!busy || locked}
                        onPick={() => {
                          if (isSingleInstant) {
                            void run("allow", false, { [entry.question]: option.label });
                          } else {
                            pick(currentStep, entry, option.label);
                          }
                        }}
                        onInspect={(opener) => openDetail(opener, {
                          title: "选项完整内容",
                          text: option.label,
                          description: option.description,
                          pickLabel: option.label,
                        })}
                      />
                    );
                  })}
                </div>
              ) : !entry && view.summary ? (
                <pre className="na-sheet-code">{view.summary}</pre>
              ) : null}

              {showCustomBox && entry ? (
                <div className="na-sheet-custom">
                  <input
                    type="text"
                    autoFocus
                    className="na-sheet-custom-input"
                    aria-label={entry.question}
                    placeholder={entry.multiSelect ? "补充其他…" : "输入你的回答…"}
                    value={customText}
                    readOnly={!!busy}
                    onChange={(event) => typeOther(currentStep, entry, event.target.value)}
                    onKeyDown={onTextEnter}
                  />
                  {isSingleInstant ? (
                    <button
                      type="button"
                      className="na-sheet-custom-send"
                      {...approvalButton(!!busy || locked || !customText.trim())}
                      onClick={() => void run("allow", false, { [entry.question]: customText.trim() })}
                    >
                      {busy === "allow" ? "提交中…" : "发送"}
                    </button>
                  ) : null}
                </div>
              ) : null}

              {retryNotice}
              {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
            </div>

            {guidanceFailed ? (
              <div className="na-sheet-single">
                <button
                  type="button"
                  className="na-sheet-act is-yes"
                  onClick={sheetContext?.onOpenSession ?? dismissSheet}
                >
                  {sheetContext?.onOpenSession ? "打开会话" : "关闭"}
                </button>
              </div>
            ) : (
              <>
                {!isSingleInstant ? (
                  <div className="na-sheet-single">
                    {multiQ && !isLast ? (
                      <button
                        type="button"
                        className="na-sheet-act is-yes"
                        {...approvalButton(!!busy || locked || !canAdvance)}
                        onClick={() => goTo(currentStep + 1)}
                      >
                        {entry?.optional && !currentAnswered ? "跳过本题" : "下一题"}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="na-sheet-act is-yes"
                        {...approvalButton(!!busy || locked || !complete)}
                        onClick={() => void run("allow")}
                      >
                        {busy === "allow" ? "提交中…" : isTerminalPrompt ? "确认" : "提交"}
                      </button>
                    )}
                  </div>
                ) : null}

                <div className="na-sheet-links">
                  {allowOther && entry && entry.options.length > 0 && !customOpen ? (
                    <button type="button" {...approvalButton(!!busy)} onClick={() => setCustomOpen(true)}>自己写</button>
                  ) : null}
                  {sheetContext?.onSnooze ? (
                    <button type="button" {...approvalButton(!!busy)} onClick={sheetContext.onSnooze}>稍后</button>
                  ) : null}
                  {sheetContext?.onOpenSession ? (
                    <button type="button" onClick={sheetContext.onOpenSession}>打开会话</button>
                  ) : null}
                  <div className="na-sheet-more-wrap" ref={moreWrapRef}>
                    <button
                      ref={moreBtnRef}
                      type="button"
                      aria-haspopup="menu"
                      aria-expanded={moreOpen}
                      {...approvalButton(!!busy)}
                      onClick={() => setMoreOpen((open) => !open)}
                    >
                      更多
                    </button>
                    {moreOpen ? (
                      <div
                        className="na-sheet-more-menu"
                        role="menu"
                        onKeyDown={(event) => {
                          if (event.key === "Escape" && !event.nativeEvent.isComposing) {
                            event.preventDefault();
                            event.stopPropagation();
                            setMoreOpen(false);
                            moreBtnRef.current?.focus({ preventScroll: true });
                          }
                        }}
                      >
                        <button
                          type="button"
                          role="menuitem"
                          {...approvalButton(!!busy || locked)}
                          onClick={() => void run("discuss")}
                        >
                          先聊两句
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          {...approvalButton(!!busy || locked)}
                          onClick={() => void run("skip")}
                        >
                          跳过
                        </button>
                        {!isTerminalPrompt ? (
                          <button
                            type="button"
                            role="menuitem"
                            className="is-danger"
                            {...approvalButton(!!busy || locked)}
                            onClick={() => void run("deny")}
                          >
                            拒绝
                          </button>
                        ) : null}
                      </div>
                    ) : null}
                  </div>
                </div>
              </>
            )}
          </article>
        </div>
        {detailModal}
      </>
    );
  }

  return (
    <>
      <div
        className="na-request-modal-overlay"
        style={overlayStyle}
        inert={Boolean(detail)}
        onClick={(event) => {
          if (event.target === event.currentTarget && onMinimize) onMinimize();
        }}
      >
        <article
          ref={cardRef}
          data-approval-key={onMinimize && !detail ? "" : undefined}
          className="cli-request na-island is-question is-modal na-ask"
          role="dialog"
          aria-modal="true"
          data-kind={view.kind}
          data-state={state}
          data-multi-q={multiQ ? "1" : undefined}
          aria-label="Agent 的提问"
        >
          <span className="na-request-grabber" aria-hidden="true" />
          <div className="na-request-modal-head">
            <div className="na-request-modal-head-left">
              <span className="na-request-modal-title">Agent 提问</span>
              {entry?.header ? <span className="na-island-q-tag"><RollText text={entry.header} down={shown.back}/></span> : null}
              {showQueue ? <span className="na-island-queue-badge">待审 1 / {queueCount}</span> : null}
            </div>
            {collapse}
          </div>

          <div className="na-request-modal-body">
            {/* The live question comes first; the leaving copy is positioned over it and inert. */}
            <div ref={viewportRef} className="na-island-questions na-ask-viewport" data-sliding={sliding ? "" : undefined} aria-live="polite">
              <div ref={inRef} key={`q-${currentStep}`} className="na-ask-slide">
                {entry ? renderQuestion(currentStep, true) : view.summary ? <pre className="cli-request-summary">{view.summary}</pre> : null}
              </div>
              {sliding ? (
                <div ref={outRef} key={`out-${shown.serial}`} className="na-ask-slide is-out" inert aria-hidden="true">
                  {renderQuestion(shown.from!, false)}
                </div>
              ) : null}
            </div>
            {retryNotice}
            {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
          </div>

          <div className="na-island-q-foot na-request-modal-foot">
            {multiQ ? (
              <div className="na-island-q-nav na-ask-steps">
                <button type="button" className="na-ask-nav" aria-label="上一题" {...approvalButton(!!busy || isFirst)} onClick={() => goTo(currentStep - 1)}>
                  <ChevronUp size={15} aria-hidden="true"/>
                </button>
                <span className="na-island-q-step"><RollText text={String(currentStep + 1)} down={shown.back}/> / {questions.length}</span>
                <button type="button" className="na-ask-nav" aria-label="下一题" {...approvalButton(!!busy || isLast || !canAdvance)} onClick={() => goTo(currentStep + 1)}>
                  <ChevronDown size={15} aria-hidden="true"/>
                </button>
              </div>
            ) : <span/>}
            <div className="cli-request-actions na-island-pill">
              {secondaryActions}
              <ConversationActionButton tone="dark" {...approvalButton(!!busy || locked)} onClick={() => void run("deny")}>
                {busy === "deny" ? "拒绝中…" : "拒绝"}
              </ConversationActionButton>
              {multiQ && !isLast ? (
                <ConversationActionButton {...approvalButton(!!busy || !canAdvance)} data-key={onMinimize ? "↩" : undefined} onClick={() => goTo(currentStep + 1)}>
                  {entry?.optional && !currentAnswered ? "跳过本题" : "继续"}
                </ConversationActionButton>
              ) : (
                <ConversationActionButton {...approvalButton(!!busy || locked || !complete)} data-key={onMinimize ? "↩" : undefined} onClick={() => void run("allow")}>
                  {busy === "allow" ? "提交中…" : "提交"}
                </ConversationActionButton>
              )}
            </div>
          </div>
        </article>
      </div>
      {detailModal}
    </>
  );
}

function MobileSheetOptionRow({
  option,
  index,
  checked,
  multi,
  showMark,
  disabled,
  onPick,
  onInspect,
}: {
  option: CliRequestQuestion["options"][number];
  index: number;
  checked: boolean;
  multi: boolean;
  showMark: boolean;
  disabled: boolean;
  onPick(): void;
  onInspect(opener: HTMLButtonElement): void;
}) {
  const { labelRef, descRef, overflows } = useTruncated(option.label, option.description, 44);
  return (
    <div className="na-sheet-opt-row">
      <button
        type="button"
        className="na-sheet-opt"
        data-checked={checked ? "1" : "0"}
        {...approvalButton(disabled)}
        onClick={onPick}
      >
        {showMark ? <ChoiceMark multi={multi} /> : null}
        <span className="na-sheet-opt-copy">
          <span ref={labelRef} className="na-sheet-opt-label">{option.label}</span>
          {option.description ? <small ref={descRef}>{option.description}</small> : null}
        </span>
      </button>
      {overflows ? (
        <button
          type="button"
          className="na-sheet-opt-detail"
          aria-label={`查看第 ${index + 1} 个选项详情`}
          {...approvalButton(disabled)}
          onClick={(event) => onInspect(event.currentTarget)}
        >
          详情
        </button>
      ) : null}
    </div>
  );
}
