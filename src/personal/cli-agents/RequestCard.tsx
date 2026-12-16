// One permission or question request of a session.
// Pending permission & question requests open as an independent modal (bottom sheet on mobile,
// centered dialog on desktop) with a minimize pill to peek back at the transcript, and an
// outside "详情" button for truncated options/commands.
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { ConversationActionButton } from "../components/ConversationActionButton";
import { SecretCard } from "../components/SecretCards";
import type { CliAnswerDecision, CliRequestQuestion } from "../../../shared/cli-agents";
import { cliErrorText, CliApiError } from "./api";
import {
  answersComplete,
  answersFor,
  CARD_STATE_TEXT,
  cardState,
  OTHER_CHOICE,
  questionAnswered,
  toggleChoice,
  type OtherAnswers,
  type RequestRecord,
  type Selection,
} from "./requests";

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
}

// A floating conversation unmounts on collapse or switch. Key drafts by the
// live request, so a resolved or replaced card cannot transfer answers to a new one.
const drafts = new WeakMap<RequestRecord, { selection: Selection; other: OtherAnswers; index: number }>();

const OPTION_LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";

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

function OptionChoiceRow({
  option,
  letter,
  name,
  checked,
  multi,
  disabled,
  onSelect,
  onInspect,
}: {
  option: CliRequestQuestion["options"][number];
  letter: string;
  name: string;
  checked: boolean;
  multi: boolean;
  disabled: boolean;
  onSelect(): void;
  onInspect(): void;
}) {
  const { labelRef, descRef, overflows } = useTruncated(option.label, option.description, 32);

  return (
    <div className="na-island-opt-row">
      <label className="cli-choice na-island-opt" data-checked={checked ? "1" : "0"} data-multi={multi ? "1" : "0"}>
        <input
          type={multi ? "checkbox" : "radio"}
          className="na-sr"
          name={name}
          checked={checked}
          disabled={disabled}
          onChange={onSelect}
        />
        <span className="na-island-mark" aria-hidden="true">
          {checked ? "✓" : multi ? "" : letter}
        </span>
        <span className="na-island-opt-copy">
          <span ref={labelRef} className="na-island-opt-label" title={option.label}>{option.label}</span>
          {option.description ? <small ref={descRef} title={option.description}>{option.description}</small> : null}
        </span>
      </label>
      {overflows ? (
        <button
          type="button"
          className="na-island-detail-btn"
          aria-label={`查看选项 ${letter} 详情`}
          disabled={disabled}
          onClick={onInspect}
        >
          详情
        </button>
      ) : null}
    </div>
  );
}

function PermissionCommandRow({
  summary,
  disabled,
  onInspect,
}: {
  summary: string;
  disabled: boolean;
  onInspect(): void;
}) {
  const { labelRef, overflows } = useTruncated(summary, undefined, 72);
  return (
    <div className="na-island-perm-cmd-row">
      <div className="na-island-perm-cmd-box">
        <code ref={labelRef} className="na-island-summary" title={summary}>{summary}</code>
      </div>
      {overflows ? (
        <button
          type="button"
          className="na-island-detail-btn"
          aria-label="查看完整命令详情"
          disabled={disabled}
          onClick={onInspect}
        >
          详情
        </button>
      ) : null}
    </div>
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
}: RequestCardProps) {
  const { view } = record;
  const state = cardState(record, now);
  const pending = state === "pending";
  const question = view.kind === "question";
  const saved = keepDraft && pending && question ? drafts.get(record) : undefined;
  const [selection, setSelection] = useState<Selection>(saved?.selection ?? {});
  const [other, setOther] = useState<OtherAnswers>(saved?.other ?? {});
  const [stepState, setStepState] = useState<{ id: string; index: number }>({ id: view.id, index: saved?.index ?? 0 });
  const [busy, setBusy] = useState<CliAnswerDecision | "always" | null>(null);
  const [error, setError] = useState("");
  const [detail, setDetail] = useState<DetailSheetState | null>(null);
  const bodyRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (keepDraft && pending && question) drafts.set(record, { selection, other, index: stepState.index });
  }, [record, keepDraft, pending, question, selection, other, stepState.index]);

  useEffect(() => {
    setDetail(null);
  }, [view.id, stepState.index]);

  if ((view.kind === "secret-fill" || view.kind === "secret-reveal") && view.secret) {
    return (
      <article className="cli-request na-island is-secret" data-kind={view.kind} data-state={state} aria-label={view.summary || "密钥卡片"}>
        <SecretCard card={view.secret} compact />
      </article>
    );
  }
  const canAlways = !question && view.always === true;

  const run = async (decision: CliAnswerDecision, always = false) => {
    if (busy) return;
    setBusy(always ? "always" : decision);
    setError("");
    try {
      await onAnswer(
        view.id,
        decision,
        question && decision === "allow" && view.questions ? answersFor(view.questions, selection, other) : undefined,
        always || undefined,
      );
    } catch (cause) {
      setError(answerErrorText(cause));
    } finally {
      setBusy(null);
    }
  };

  if (!pending) {
    const tone = state === "denied" ? "deny" : state === "allowed" || state === "always" || state === "answered" ? "ok" : "idle";
    const resolvedLabel = question ? (view.questions?.map((entry) => entry.question).join(" / ") || view.summary || "提问") : view.tool;
    return (
      <article
        className="cli-request na-island is-resolved"
        data-kind={view.kind}
        data-state={state}
        data-tone={tone}
        aria-label={question ? "Agent 的提问" : `${view.tool} 的权限请求`}
      >
        <span className="na-island-dot" aria-hidden="true" />
        <strong className="na-island-resolved-name">{resolvedLabel}</strong>
        <span className="na-island-resolved-state">· {CARD_STATE_TEXT[state]}</span>
      </article>
    );
  }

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
  const complete = !question || answersComplete(questions, selection, other);
  const showQueue = queueCount > 1;

  if (minimized && onExpand) {
    const entry = questions[currentStep];
    const summaryLabel = question
      ? `Agent 提问${multiQ ? ` (${currentStep + 1}/${questions.length})` : ""}：${entry?.question || view.summary || "等你回复"}`
      : `待审批 · ${view.tool} ${toolVerb(view.tool)}${view.summary ? `：${view.summary}` : ""}`;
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

  const scrollBodyToBottom = () => {
    window.setTimeout(() => {
      const body = bodyRef.current;
      if (body && typeof body.scrollTo === "function") {
        body.scrollTo({ top: body.scrollHeight, behavior: "smooth" });
      }
    }, 80);
  };

  const detailModal = detail ? (
    <div
      className="na-request-detail-overlay"
      onClick={(event) => {
        if (event.target === event.currentTarget) setDetail(null);
      }}
    >
      <div className="na-request-detail-card" role="dialog" aria-modal="true" aria-label={detail.title}>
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
              disabled={!!busy}
              onClick={() => {
                const label = detail.pickLabel!;
                const entry = questions[currentStep];
                const isMulti = entry?.multiSelect === true;
                const isLastStep = currentStep >= questions.length - 1;
                setSelection((current) => toggleChoice(current, currentStep, label, isMulti));
                setDetail(null);
                if (!isMulti && multiQ && !isLastStep) setStep(currentStep + 1);
              }}
            >
              选择此项
            </ConversationActionButton>
          </div>
        ) : null}
      </div>
    </div>
  ) : null;

  if (!question) {
    return (
      <>
        <div
          className="na-request-modal-overlay"
          onClick={(event) => {
            if (event.target === event.currentTarget && onMinimize) onMinimize();
          }}
        >
          <article
            className="cli-request na-island is-permission is-modal"
            role="dialog"
            aria-modal="true"
            data-kind={view.kind}
            data-state={state}
            aria-label={`${view.tool} 的权限请求`}
          >
            <span className="na-request-grabber" aria-hidden="true" />
            <div className="na-request-modal-head">
              <div className="na-request-modal-head-left">
                <span className="na-island-q-tag">权限审批</span>
                <span className="na-request-modal-title">{view.tool} · {toolVerb(view.tool)}</span>
                {showQueue ? <span className="na-island-queue-badge">待审 1 / {queueCount}</span> : null}
              </div>
              {onMinimize ? (
                <button type="button" className="na-request-collapse-btn" aria-label="收起" onClick={onMinimize}>
                  收起
                </button>
              ) : null}
            </div>

            <div ref={bodyRef} className="na-request-modal-body">
              <div className="na-island-meta">
                <strong>{view.tool}</strong>
                <span>· {toolVerb(view.tool)}</span>
              </div>
              {view.summary ? (
                <PermissionCommandRow
                  summary={view.summary}
                  disabled={!!busy}
                  onInspect={() => setDetail({ title: `${view.tool} 完整内容`, text: view.summary, mono: true })}
                />
              ) : null}
              {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
            </div>

            <div className="na-request-modal-foot">
              <span className="na-request-modal-foot-hint">授权前不会执行</span>
              <div className="cli-request-actions na-island-pill">
                <ConversationActionButton tone="dark" disabled={!!busy} onClick={() => void run("deny")}>
                  {busy === "deny" ? "拒绝中…" : "拒绝"}
                </ConversationActionButton>
                {canAlways ? (
                  <ConversationActionButton
                    disabled={!!busy}
                    aria-label="本会话总是允许"
                    title="本会话总是允许"
                    onClick={() => void run("allow", true)}
                  >
                    {busy === "always" ? "处理中…" : "总是"}
                  </ConversationActionButton>
                ) : null}
                <ConversationActionButton disabled={!!busy} onClick={() => void run("allow")}>
                  {busy === "allow" ? "允许中…" : "允许"}
                </ConversationActionButton>
              </div>
            </div>
          </article>
        </div>
        {detailModal}
      </>
    );
  }

  const entry = questions[currentStep];
  const isFirst = currentStep === 0;
  const isLast = currentStep >= questions.length - 1;
  const multi = entry?.multiSelect === true;
  const chosen = selection[currentStep] ?? [];
  const otherChecked = chosen.includes(OTHER_CHOICE);
  const allowOther = Boolean(entry) && view.tool !== "TerminalPrompt" && entry.allowOther !== false;
  const currentAnswered = entry ? questionAnswered(entry, currentStep, selection, other) : false;
  const canAdvance = currentAnswered || entry?.optional === true;

  const onTextEnter = (event: import("react").KeyboardEvent<HTMLInputElement>) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing || busy) return;
    event.preventDefault();
    if (multiQ && !isLast) {
      if (canAdvance) setStep(currentStep + 1);
    } else if (complete) {
      void run("allow");
    }
  };

  const selectOption = (label: string) => {
    setSelection((current) => toggleChoice(current, currentStep, label, multi));
    if (!multi && multiQ && !isLast) setStep(currentStep + 1);
  };

  return (
    <>
      <div
        className="na-request-modal-overlay"
        onClick={(event) => {
          if (event.target === event.currentTarget && onMinimize) onMinimize();
        }}
      >
        <article
          className="cli-request na-island is-question is-modal"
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
              {multiQ ? <span className="na-island-q-step">{currentStep + 1} / {questions.length}</span> : null}
              {entry?.header ? <span className="na-island-q-tag">{entry.header}</span> : null}
              <span className="na-request-modal-title">Agent 提问</span>
              {showQueue ? <span className="na-island-queue-badge">待审 1 / {queueCount}</span> : null}
            </div>
            {onMinimize ? (
              <button type="button" className="na-request-collapse-btn" aria-label="收起" onClick={onMinimize}>
                收起
              </button>
            ) : null}
          </div>

          <div ref={bodyRef} className="na-request-modal-body">
            <div className="na-island-questions">
              {entry ? (
                <fieldset key={currentStep} className="cli-ask na-island-q" disabled={!!busy}>
                  <legend className="na-island-q-head">
                    <span className="na-island-q-title">
                      <span className="na-island-q-text" title={entry.question}>{entry.question}</span>
                    </span>
                    <span className="na-island-q-meta">
                      {entry.optional ? <small className="na-island-q-hint">可选</small> : null}
                      {multi ? <small className="na-island-q-hint">可多选</small> : null}
                    </span>
                  </legend>

                  {entry.options.length > 0 ? (
                    <>
                      <div className={multi ? "na-island-grid" : "na-island-stack"}>
                        {entry.options.map((option, optIndex) => {
                          const checked = chosen.includes(option.label);
                          const letter = OPTION_LETTERS[optIndex] ?? String(optIndex + 1);
                          return (
                            <OptionChoiceRow
                              key={option.label}
                              option={option}
                              letter={letter}
                              name={`${view.id}:${currentStep}`}
                              checked={checked}
                              multi={multi}
                              disabled={!!busy}
                              onSelect={() => selectOption(option.label)}
                              onInspect={() =>
                                setDetail({
                                  title: `选项 ${letter} 完整内容`,
                                  text: option.label,
                                  description: option.description,
                                  pickLabel: option.label,
                                })
                              }
                            />
                          );
                        })}
                      </div>

                      {allowOther ? (
                        <div className="na-island-other-box" data-checked={otherChecked ? "1" : "0"}>
                          <button
                            type="button"
                            className="na-island-other-trigger"
                            aria-pressed={otherChecked}
                            disabled={!!busy}
                            onClick={() => {
                              setSelection((current) => toggleChoice(current, currentStep, OTHER_CHOICE, multi));
                              scrollBodyToBottom();
                            }}
                          >
                            <span className="na-island-mark" data-multi={multi ? "1" : "0"} aria-hidden="true">{otherChecked ? "✓" : multi ? "" : "…"}</span>
                            <span className="na-island-opt-label">{multi ? "其他补充" : "其他（自定义输入）"}</span>
                          </button>
                          {otherChecked ? (
                            <div className="na-island-other-field">
                              <input
                                type="text"
                                autoFocus
                                className="na-island-other-input"
                                aria-label={`${entry.question} 其他内容`}
                                placeholder={multi ? "输入补充内容…" : "输入自定义回复…"}
                                value={other[currentStep] ?? ""}
                                onFocus={scrollBodyToBottom}
                                onChange={(event) => setOther((current) => ({ ...current, [currentStep]: event.target.value }))}
                                onKeyDown={onTextEnter}
                              />
                            </div>
                          ) : null}
                        </div>
                      ) : null}
                    </>
                  ) : (
                    <input
                      type="text"
                      autoFocus
                      className="na-island-other-input"
                      aria-label={entry.question}
                      placeholder={entry.optional ? "输入回复（可选）…" : "输入回复…"}
                      value={other[currentStep] ?? ""}
                      onFocus={scrollBodyToBottom}
                      onChange={(event) => setOther((current) => ({ ...current, [currentStep]: event.target.value }))}
                      onKeyDown={onTextEnter}
                    />
                  )}
                </fieldset>
              ) : view.summary ? <pre className="cli-request-summary">{view.summary}</pre> : null}
            </div>
            {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
          </div>

          <div className="na-island-q-foot na-request-modal-foot">
            <div className="na-island-q-nav">
              {multiQ && !isFirst ? (
                <ConversationActionButton tone="dark" disabled={!!busy} onClick={() => setStep((s) => s - 1)}>
                  上一题
                </ConversationActionButton>
              ) : null}
            </div>
            <div className="cli-request-actions na-island-pill">
              <ConversationActionButton tone="dark" disabled={!!busy} onClick={() => void run("deny")}>
                {busy === "deny" ? "拒绝中…" : "拒绝"}
              </ConversationActionButton>
              {multiQ && !isLast ? (
                <ConversationActionButton disabled={!!busy || !canAdvance} onClick={() => setStep((s) => s + 1)}>
                  {entry?.optional && !currentAnswered ? "跳过" : "下一题"}
                </ConversationActionButton>
              ) : (
                <ConversationActionButton disabled={!!busy || !complete} onClick={() => void run("allow")}>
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
