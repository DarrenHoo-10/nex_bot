// One permission or question request of a session rendered as a Floating Glass Island.
// Pending islands can be answered (including custom "其他" text for questions);
// closed islands collapse into a compact centered status pill.
import { useLayoutEffect, useRef, useState } from "react";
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
  /** Another pending card is open: this one shows as a single line that opens it. */
  collapsed?: boolean;
  onExpand?(): void;
}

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

/** A long question shows a few lines until it is opened. */
function QuestionText({ text }: { text: string }) {
  const ref = useRef<HTMLSpanElement>(null);
  const [open, setOpen] = useState(false);
  const [long, setLong] = useState(false);
  useLayoutEffect(() => {
    const node = ref.current;
    if (!node || open) return;
    const check = () => setLong(node.scrollHeight > node.clientHeight + 1);
    check();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(check);
    observer.observe(node);
    return () => observer.disconnect();
  }, [text, open]);
  return (
    <>
      <span ref={ref} className="na-island-q-text" data-clamped={open ? undefined : "1"}>{text}</span>
      {long ? (
        <button type="button" className="na-island-q-more" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
          {open ? "收起" : "展开"}
        </button>
      ) : null}
    </>
  );
}

export function RequestCard({ record, now, onAnswer, collapsed, onExpand }: RequestCardProps) {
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
  const [selection, setSelection] = useState<Selection>({});
  const [other, setOther] = useState<OtherAnswers>({});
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

  if (pending && collapsed) {
    const first = view.questions?.[0];
    const label = question ? (first?.header || first?.question || view.summary || "提问") : view.tool;
    return (
      <article className="cli-request na-island is-collapsed" data-kind={view.kind} data-state={state} aria-label={question ? "Agent 的提问" : `${view.tool} 的权限请求`}>
        <button type="button" className="na-island-collapsed" onClick={onExpand}>
          <span className="na-island-dot" aria-hidden="true" />
          <strong className="na-island-resolved-name">{label}</strong>
          <span className="na-island-resolved-state">· {question ? CARD_STATE_TEXT.pending : toolVerb(view.tool)}</span>
        </button>
      </article>
    );
  }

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
  const allowOther = view.tool !== "TerminalPrompt";
  const complete = !question || answersComplete(questions, selection, other);

  if (!question) {
    return (
      <article className="cli-request na-island is-permission" data-kind={view.kind} data-state={state} aria-label={`${view.tool} 的权限请求`}>
        <div className="na-island-perm-row">
          <div className="na-island-copy">
            <div className="na-island-meta">
              <strong>{view.tool}</strong>
              <span>· {toolVerb(view.tool)}</span>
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

  return (
    <article
      className="cli-request na-island is-question"
      data-kind={view.kind}
      data-state={state}
      data-multi-q={multiQ ? "1" : undefined}
      aria-label="Agent 的提问"
    >
      <div className="na-island-questions">
        {questions.length ? questions.map((entry, index) => {
          const multi = entry.multiSelect === true;
          const chosen = selection[index] ?? [];
          const otherChecked = chosen.includes(OTHER_CHOICE);
          return (
            <fieldset key={index} className="cli-ask na-island-q" disabled={!!busy}>
              <legend className="na-island-q-head">
                <span className="na-island-q-title">
                  {multiQ ? <span className="na-island-q-step">{index + 1} / {questions.length}</span> : null}
                  {!multiQ && entry.header ? <span className="na-island-q-tag">{entry.header}</span> : null}
                  <QuestionText text={entry.question} />
                </span>
                {multi ? <small className="na-island-q-hint">可多选</small> : null}
              </legend>

              <div className={multiQ ? "na-island-chips" : multi ? "na-island-grid" : "na-island-stack"}>
                {entry.options.map((option, optIndex) => {
                  const checked = chosen.includes(option.label);
                  const letter = OPTION_LETTERS[optIndex] ?? String(optIndex + 1);
                  return (
                    <label key={option.label} className="cli-choice na-island-opt" data-checked={checked ? "1" : "0"} data-multi={multi ? "1" : "0"}>
                      <input
                        type={multi ? "checkbox" : "radio"}
                        className="na-sr"
                        name={`${view.id}:${index}`}
                        checked={checked}
                        onChange={() => setSelection((current) => toggleChoice(current, index, option.label, multi))}
                      />
                      <span className="na-island-mark" aria-hidden="true">
                        {checked ? "✓" : multi ? (multiQ ? "+" : "") : letter}
                      </span>
                      <span className="na-island-opt-copy">
                        <span className="na-island-opt-label">{option.label}</span>
                        {!multiQ && option.description ? <small>{option.description}</small> : null}
                      </span>
                    </label>
                  );
                })}

                {allowOther && multiQ ? (
                  <button
                    type="button"
                    className="na-island-opt na-island-other-chip"
                    data-checked={otherChecked ? "1" : "0"}
                    aria-pressed={otherChecked}
                    disabled={!!busy}
                    onClick={() => setSelection((current) => toggleChoice(current, index, OTHER_CHOICE, multi))}
                  >
                    <span className="na-island-mark" aria-hidden="true">{otherChecked ? "✓" : "…"}</span>
                    <span className="na-island-opt-label">其他…</span>
                  </button>
                ) : null}
              </div>

              {allowOther && !multiQ ? (
                <div className="na-island-other-box" data-checked={otherChecked ? "1" : "0"}>
                  <button
                    type="button"
                    className="na-island-other-trigger"
                    aria-pressed={otherChecked}
                    disabled={!!busy}
                    onClick={() => setSelection((current) => toggleChoice(current, index, OTHER_CHOICE, multi))}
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
                        value={other[index] ?? ""}
                        onChange={(event) => setOther((current) => ({ ...current, [index]: event.target.value }))}
                      />
                    </div>
                  ) : null}
                </div>
              ) : allowOther && otherChecked ? (
                <input
                  type="text"
                  autoFocus
                  className="na-island-other-input"
                  aria-label={`${entry.question} 其他内容`}
                  placeholder="输入自定义内容…"
                  value={other[index] ?? ""}
                  onChange={(event) => setOther((current) => ({ ...current, [index]: event.target.value }))}
                />
              ) : null}
            </fieldset>
          );
        }) : view.summary ? <pre className="cli-request-summary">{view.summary}</pre> : null}
      </div>

      {error ? <small role="alert" className="cli-composer-error na-island-error">{error}</small> : null}

      <div className="na-island-q-foot">
        <div className="cli-request-actions na-island-pill">
          <ConversationActionButton tone="dark" disabled={!!busy} onClick={() => void run("deny")}>
            {busy === "deny" ? "拒绝中…" : "拒绝"}
          </ConversationActionButton>
          <ConversationActionButton disabled={!!busy || !complete} onClick={() => void run("allow")}>
            {busy === "allow" ? "提交中…" : "提交"}
          </ConversationActionButton>
        </div>
      </div>
    </article>
  );
}
