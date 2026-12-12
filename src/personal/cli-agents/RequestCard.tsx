// One permission or question request of a session rendered as a Floating Glass Island.
// Pending islands are handled strictly one at a time, and multi-question forms step through
// one question at a time (auto-advancing on single-choice picks, with "上一题" to go back).
import { useEffect, useState } from "react";
import { ConversationActionButton } from "../components/ConversationActionButton";
import { SecretCard } from "../components/SecretCards";
import type { CliAnswerDecision } from "../../../shared/cli-agents";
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

export function RequestCard({ record, now, onAnswer, queueCount = 1, keepDraft }: RequestCardProps) {
  const { view } = record;
  const state = cardState(record, now);
  if ((view.kind === "secret-fill" || view.kind === "secret-reveal") && view.secret) {
    return (
      <article className="cli-request na-island is-secret" data-kind={view.kind} data-state={state} aria-label={view.summary || "密钥卡片"}>
        <SecretCard card={view.secret} compact />
      </article>
    );
  }
  const pending = state === "pending";
  const question = view.kind === "question";
  const saved = keepDraft && pending && question ? drafts.get(record) : undefined;
  const [selection, setSelection] = useState<Selection>(saved?.selection ?? {});
  const [other, setOther] = useState<OtherAnswers>(saved?.other ?? {});
  const [stepState, setStepState] = useState<{ id: string; index: number }>({ id: view.id, index: saved?.index ?? 0 });
  useEffect(() => {
    if (keepDraft && pending && question) drafts.set(record, { selection, other, index: stepState.index });
  }, [record, keepDraft, pending, question, selection, other, stepState.index]);
  const [busy, setBusy] = useState<CliAnswerDecision | "always" | null>(null);
  const [error, setError] = useState("");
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

  if (!question) {
    return (
      <article className="cli-request na-island is-permission" data-kind={view.kind} data-state={state} aria-label={`${view.tool} 的权限请求`}>
        <div className="na-island-perm-row">
          <div className="na-island-copy">
            <div className="na-island-meta">
              <strong>{view.tool}</strong>
              <span>· {toolVerb(view.tool)}</span>
              {showQueue ? <span className="na-island-queue-badge">待审 1 / {queueCount}</span> : null}
            </div>
            {view.summary ? <code className="na-island-summary" title={view.summary}>{view.summary}</code> : null}
          </div>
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
        {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}
      </article>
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

  return (
    <article
      className="cli-request na-island is-question"
      data-kind={view.kind}
      data-state={state}
      data-multi-q={multiQ ? "1" : undefined}
      aria-label="Agent 的提问"
    >
      <div className="na-island-questions">
        {entry ? (
          <fieldset key={currentStep} className="cli-ask na-island-q" disabled={!!busy}>
            <legend className="na-island-q-head">
              <span className="na-island-q-title">
                {multiQ ? <span className="na-island-q-step">{currentStep + 1} / {questions.length}</span> : null}
                {entry.header ? <span className="na-island-q-tag">{entry.header}</span> : null}
                <span className="na-island-q-text" title={entry.question}>{entry.question}</span>
              </span>
              <span className="na-island-q-meta">
                {entry.optional ? <small className="na-island-q-hint">可选</small> : null}
                {multi ? <small className="na-island-q-hint">可多选</small> : null}
                {showQueue ? <span className="na-island-queue-badge">待审 1 / {queueCount}</span> : null}
              </span>
            </legend>

            {entry.options.length > 0 ? (
              <>
                <div className={multi ? "na-island-grid" : "na-island-stack"}>
                  {entry.options.map((option, optIndex) => {
                    const checked = chosen.includes(option.label);
                    const letter = OPTION_LETTERS[optIndex] ?? String(optIndex + 1);
                    return (
                      <label key={option.label} className="cli-choice na-island-opt" data-checked={checked ? "1" : "0"} data-multi={multi ? "1" : "0"}>
                        <input
                          type={multi ? "checkbox" : "radio"}
                          className="na-sr"
                          name={`${view.id}:${currentStep}`}
                          checked={checked}
                          onChange={() => {
                            setSelection((current) => toggleChoice(current, currentStep, option.label, multi));
                            if (!multi && multiQ && !isLast) setStep(currentStep + 1);
                          }}
                        />
                        <span className="na-island-mark" aria-hidden="true">
                          {checked ? "✓" : multi ? "" : letter}
                        </span>
                        <span className="na-island-opt-copy">
                          <span className="na-island-opt-label" title={option.label}>{option.label}</span>
                          {option.description ? <small title={option.description}>{option.description}</small> : null}
                        </span>
                      </label>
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
                      onClick={() => setSelection((current) => toggleChoice(current, currentStep, OTHER_CHOICE, multi))}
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
                onChange={(event) => setOther((current) => ({ ...current, [currentStep]: event.target.value }))}
                onKeyDown={onTextEnter}
              />
            )}
          </fieldset>
        ) : view.summary ? <pre className="cli-request-summary">{view.summary}</pre> : null}
      </div>

      {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}

      <div className="na-island-q-foot">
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
  );
}
