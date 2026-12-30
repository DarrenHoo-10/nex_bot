// One card per collaboration, updated in place: relay steps, status line, decisions, and member permissions.
import { Fragment, useEffect, useRef, useState, useSyncExternalStore, type FormEvent } from "react";
import { Check, ChevronRight, MoreHorizontal, Square } from "lucide-react";
import { BOT_DECISION_MAX, type BotCollaboration, type BotCollaborationMember } from "../../../shared/bot-collaboration";
import type { AskOption } from "../../../shared/task-asks";
import { parseCliKey, type CliRequestView } from "../../../shared/cli-agents";
import { formatTeamStopReason } from "../cli-agents/team";
import { userErrorText } from "../../lib/http-errors";
import {
  activeMemberName,
  collaborationOpen,
  collaborationOutcomeParts,
  collaborationState,
  collaborationStatusLine,
  currentStep,
  decisionConflictMessage,
  formatCollaborationDuration,
  isDecisionConflict,
  memberCanHandoff,
  memberLabel,
  memberState,
  requestChoices,
  requestDetail,
  requestTitle,
  shouldShowRelay,
  useCollaborations,
  type RequestChoice,
} from "../bot-collaborations";
import { PermissionDetailBody } from "../cli-agents/RequestCard";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import { usePhoneWidth } from "../cli-agents/use-phone-width";
import { parsePermissionDetail } from "../cli-agents/waiting-queue";
import { approvalButton } from "../ui/overlay";
import { CollaborationRelayBar } from "./CollaborationRelayBar";
import { CollaborationShots } from "./CollaborationShots";
import { ReviewIssues } from "./ReviewIssues";
import { WorkerHandoffDialog, type WorkerHandoffTarget } from "./WorkerHandoffDialog";
import "./bot-collaboration.css";

export const collaborationAnchor = (id: string) => `collaboration-${id}`;

// One shared minute clock for all running collaboration cards (never a timer per card).
let sharedNow = Date.now();
let sharedTimer: number | undefined;
const clockListeners = new Set<() => void>();
function subscribeMinuteClock(listener: () => void) {
  clockListeners.add(listener);
  if (sharedTimer === undefined && typeof window !== "undefined") {
    sharedNow = Date.now();
    sharedTimer = window.setInterval(() => {
      sharedNow = Date.now();
      for (const notify of clockListeners) notify();
    }, 15_000);
  }
  return () => {
    clockListeners.delete(listener);
    if (clockListeners.size === 0 && sharedTimer !== undefined) {
      window.clearInterval(sharedTimer);
      sharedTimer = undefined;
    }
  };
}
function noopSubscribe() {
  return () => {};
}
function getSharedNow() {
  return sharedNow;
}

function Clock({ from, to }: { from: number; to: number | null }) {
  const now = useSyncExternalStore(
    to === null ? subscribeMinuteClock : noopSubscribe,
    getSharedNow,
    getSharedNow,
  );
  return <time className="collab-clock">{formatCollaborationDuration((to ?? now) - from, to !== null)}</time>;
}

export function CollaborationRequest({ request, who }: { request: CliRequestView; who?: string }) {
  const store = useCollaborations();
  const phone = usePhoneWidth();
  // The choice stays marked until Core drops the request, so nothing jumps back between the click and the next refresh.
  const [chosen, setChosen] = useState<string>();
  const [error, setError] = useState("");
  const submittingRef = useRef(false);
  const isPermission = request.kind === "permission";
  const parsedPerm = isPermission
    ? parsePermissionDetail(request.tool, request.summary, request.detail, parseCliKey(request.key)?.engine)
    : null;
  const incompletePerm = Boolean(parsedPerm && parsedPerm.result !== "full");
  const choices = phone && isPermission ? undefined : requestChoices(request);
  const detail = isPermission ? undefined : requestDetail(request);
  const run = async (choice: RequestChoice) => {
    if (submittingRef.current || chosen !== undefined) return;
    submittingRef.current = true;
    setChosen(choice.label);
    setError("");
    try {
      await store?.answer(request, choice.decision, choice.answers);
    } catch (failure) {
      submittingRef.current = false;
      setError(userErrorText(failure, "没有提交成功，请再试一次"));
      setChosen(undefined);
    }
  };
  const openAction = (opener: HTMLElement) => {
    if (phone && isPermission && store?.openRequest) {
      store.openRequest(request, opener);
    } else {
      store?.openSession?.(request.key);
    }
  };
  const blocked = chosen !== undefined;
  return <div className="collab-ask" role="group" aria-label={`${who ?? "助手"} 等你定`}>
    <strong>{who ? <span>{who}</span> : null}{requestTitle(request)}</strong>
    {!phone && parsedPerm ? (
      <div className="collab-ask-body">
        <PermissionDetailBody parsed={parsedPerm} resetKey={request.id} />
      </div>
    ) : detail ? <pre>{detail}</pre> : null}
    <div className="collab-ask-actions">
      {choices ? (
        <>
          {choices.map((choice) => (
            <button
              type="button"
              key={choice.label}
              title={choice.hint}
              {...approvalButton(blocked)}
              data-chosen={chosen === choice.label || undefined}
              data-primary={choice.primary || undefined}
              onClick={() => void run(choice)}
            >
              {chosen === choice.label ? <Check size={14} aria-hidden="true" /> : null}
              {choice.label}
            </button>
          ))}
          {incompletePerm ? (
            <button type="button" data-primary onClick={(e) => openAction(e.currentTarget)}>打开会话</button>
          ) : null}
        </>
      ) : (
        <button type="button" data-primary onClick={(e) => openAction(e.currentTarget)}>去处理</button>
      )}
    </div>
    {error ? <p role="alert">{error}</p> : null}
  </div>;
}

export interface CollaborationDecisionOptionsProps {
  questionId: string;
  options?: readonly AskOption[];
  locked?: boolean;
  onSubmit(answer: string): Promise<void>;
  onConflict?(): void;
}

/** Shared recommended-options + in-place custom answer controls used by BotCollaborationCard and WaitingSheet. */
export function CollaborationDecisionOptions({
  questionId,
  options,
  locked = false,
  onSubmit,
  onConflict,
}: CollaborationDecisionOptionsProps) {
  const hasOptions = Boolean(options && options.length > 0);
  const [customOpen, setCustomOpen] = useState(!hasOptions);
  const [customText, setCustomText] = useState("");
  const [pending, setPending] = useState<{ text: string; optionIndex?: number } | null>(null);
  const [error, setError] = useState("");
  const submittingRef = useRef(false);
  const imeEndedAt = useRef(0);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const prevQuestionRef = useRef(questionId);

  useEffect(() => {
    if (prevQuestionRef.current !== questionId) {
      prevQuestionRef.current = questionId;
      submittingRef.current = false;
      setPending(null);
      setError("");
      setCustomText("");
      setCustomOpen(!hasOptions);
    }
  }, [questionId, hasOptions]);

  useEffect(() => {
    if (!hasOptions) setCustomOpen(true);
  }, [hasOptions]);

  const submitAnswer = async (raw: string, optionIndex?: number) => {
    const answer = raw.trim();
    if (!answer || locked || submittingRef.current) return;
    submittingRef.current = true;
    setPending({ text: answer, optionIndex });
    setError("");
    try {
      await onSubmit(answer);
    } catch (failure) {
      submittingRef.current = false;
      setPending(null);
      if (isDecisionConflict(failure)) {
        setError(decisionConflictMessage(failure));
        onConflict?.();
      } else {
        setError(userErrorText(failure, "没有提交成功，请再试一次"));
      }
    }
  };

  const handleFormSubmit = (event?: FormEvent) => {
    event?.preventDefault();
    void submitAnswer(customText);
  };

  const blocked = locked || pending !== null;
  const showInput = !hasOptions || customOpen;

  return (
    <>
      {hasOptions ? (
        <div className="collab-opts">
          {options!.map((option, index) => {
            const best = index === 0;
            const chosen = pending?.optionIndex === index;
            return (
              <button
                type="button"
                key={`${index}:${option.label}`}
                className={`collab-opt${best ? " is-best" : ""}`}
                data-chosen={chosen ? "1" : undefined}
                {...approvalButton(blocked)}
                onClick={() => void submitAnswer(option.label, index)}
              >
                <span className="collab-opt-head">
                  {chosen ? <Check size={14} className="collab-opt-check" aria-hidden="true" /> : null}
                  <span>{best ? `${option.label} · 推荐` : option.label}</span>
                </span>
                {option.detail ? <small>{option.detail}</small> : null}
              </button>
            );
          })}
        </div>
      ) : null}

      {hasOptions && !showInput ? (
        <button
          type="button"
          className="collab-own"
          {...approvalButton(blocked)}
          onClick={() => {
            setCustomOpen(true);
            window.requestAnimationFrame(() => inputRef.current?.focus());
          }}
        >
          都不合适，我自己说
        </button>
      ) : null}

      {showInput ? (
        <form className="collab-own-form" onSubmit={handleFormSubmit}>
          <textarea
            ref={inputRef}
            rows={1}
            maxLength={BOT_DECISION_MAX}
            value={customText}
            readOnly={blocked}
            aria-label="自己写决定"
            placeholder="写下你的决定…"
            onChange={(event) => {
              if (!blocked) setCustomText(event.target.value);
            }}
            onCompositionEnd={() => { imeEndedAt.current = Date.now(); }}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150) {
                return;
              }
              event.preventDefault();
              handleFormSubmit();
            }}
          />
          <button
            type="submit"
            className="collab-own-send"
            {...approvalButton(blocked || !customText.trim())}
          >
            {pending && pending.optionIndex === undefined ? "发送中…" : "发送"}
          </button>
        </form>
      ) : null}

      {error ? <p className="collab-decide-error" role="alert">{error}</p> : null}
    </>
  );
}

function StopCollaboration({ item }: { item: BotCollaboration }) {
  const store = useCollaborations();
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const stop = async () => {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await store?.stop(item.id);
    } catch (failure) {
      setError(userErrorText(failure, "没有停下来，请再试一次"));
    } finally {
      setBusy(false);
      setAsking(false);
    }
  };
  return <div className="collab-stop">
    {error ? <span role="alert">{error}</span> : null}
    {asking ? (
      <>
        <span>{item.members.length > 1 ? "停下所有成员？" : "停下来？"}</span>
        <button type="button" {...approvalButton(busy)} onClick={() => setAsking(false)}>不停</button>
        <button type="button" data-danger autoFocus {...approvalButton(busy)} onClick={() => void stop()}>
          {busy ? "正在停止…" : "停止"}
        </button>
      </>
    ) : (
      <button type="button" onClick={() => setAsking(true)}>
        <Square size={10} fill="currentColor" strokeWidth={0} aria-hidden="true" />停止
      </button>
    )}
  </div>;
}

export function BotCollaborationCard({ item }: { item: BotCollaboration }) {
  const store = useCollaborations();
  const running = collaborationOpen(item);
  const alone = item.members.length === 1;
  const [expanded, setExpanded] = useState(running);
  const prevRunning = useRef(running);
  useEffect(() => {
    if (prevRunning.current !== running) {
      prevRunning.current = running;
      setExpanded(running);
    }
  }, [running]);

  const [relayExpanded, setRelayExpanded] = useState(false);
  const [optimisticAnswer, setOptimisticAnswer] = useState<{ questionId: string; text: string; prevAnswerAt?: number } | null>(null);
  const [handoffTarget, setHandoffTarget] = useState<WorkerHandoffTarget | null>(null);
  const [menuMember, setMenuMember] = useState<string | null>(null);
  const menuHostRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!menuMember) return;
    const onPointerDown = (event: MouseEvent) => {
      if (menuHostRef.current && !menuHostRef.current.contains(event.target as Node)) {
        setMenuMember(null);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMenuMember(null);
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [menuMember]);

  // Clear local optimistic answer once Core reflects a new answer, changes questionId, or ends.
  useEffect(() => {
    if (!optimisticAnswer) return;
    const coreUpdated = Boolean(item.answer?.pending) || item.answer?.at !== optimisticAnswer.prevAnswerAt;
    if (!running || item.questionId !== optimisticAnswer.questionId || coreUpdated) {
      setOptimisticAnswer(null);
    }
  }, [optimisticAnswer, running, item.answer?.pending, item.answer?.at, item.questionId]);

  const activeOptimistic = optimisticAnswer
    && running
    && item.questionId === optimisticAnswer.questionId
    && !item.answer?.pending
    && item.answer?.at === optimisticAnswer.prevAnswerAt
    ? optimisticAnswer
    : null;
  const shownAnswer = activeOptimistic?.text || item.answer?.text || null;
  const answerPending = Boolean(item.answer?.pending || activeOptimistic);

  const effectiveItem = activeOptimistic
    ? { ...item, answer: { text: activeOptimistic.text, at: Date.now(), pending: true } }
    : item;
  const state = collaborationState(effectiveItem);
  const statusLine = collaborationStatusLine(effectiveItem);
  const hasRelay = shouldShowRelay(item);
  const waitingKeys = new Set(item.requests.map((request) => request.key as string));
  const outcome = collaborationOutcomeParts(item);

  const outcomeNode = outcome.hasAny ? (
    <p className="collab-line collab-outcome">
      {outcome.facts.join(" · ")}
      {outcome.facts.length > 0 && outcome.hasDiff ? " · " : ""}
      {outcome.hasDiff ? (
        <>
          <ins>+{outcome.additions}</ins> <del>−{outcome.deletions}</del>
        </>
      ) : null}
    </p>
  ) : null;

  const nameOf = (key: string) => {
    const member = item.members.find((entry) => entry.sessionKey === key);
    return member ? memberLabel(member.engine) : undefined;
  };

  const showDecisionBlock = running
    && item.status === "needs_user"
    && Boolean(item.question)
    && item.requests.length === 0
    && !answerPending;
  const showChosenAnswer = Boolean(shownAnswer) && !showDecisionBlock;

  const showEndedSummaryOnly = !running && !expanded;

  const openHandoff = (member: BotCollaborationMember) => {
    if (!member.runId) return;
    setMenuMember(null);
    setHandoffTarget({
      runId: member.runId,
      workerName: member.name,
      engine: member.engine,
      title: member.role || member.name,
      stop: member.stop,
    });
  };

  // Under the relay bar, show worker rows only when Core reports stop reasons, handoff states, or handoff capability.
  // Older Cores omit these fields so the relay-only card stays identical to before.
  const relayWorkerRows = hasRelay
    ? item.members.filter((member) =>
      !member.lead
      && (Boolean(member.stop)
        || Boolean(member.handedTo)
        || Boolean(member.takenFrom)
        || (running && memberCanHandoff(member))))
    : [];

  const renderMemberRow = (member: BotCollaborationMember) => {
    const own = memberState(member, !!member.sessionKey && waitingKeys.has(member.sessionKey), alone);
    const row = member.lead && own.tone === "run" && item.members.some((entry) => entry.phase === "needs_decision")
      ? { label: "裁决中", tone: "run" as const }
      : own;
    const stopText = formatTeamStopReason(member.stop);
    const handedText = member.handedTo ? `已交给 ${member.handedTo}` : null;
    const canHandOffNow = running && memberCanHandoff(member);
    const showPrimaryHandoff = canHandOffNow && Boolean(stopText || member.status === "failed" || member.status === "stopped");
    const showMoreHandoff = canHandOffNow && !showPrimaryHandoff;
    const prevMember = member.takenFrom
      ? item.members.find((entry) => entry.name === member.takenFrom)
      : undefined;
    const subline = handedText
      ?? stopText
      ?? (member.takenFrom && member.status === "starting"
        ? (!member.activity || member.activity === "接手中" || member.activity === item.title
          ? (prevMember ? `等 ${memberLabel(prevMember.engine)} 停下后开始` : "正在启动")
          : member.activity)
        : (member.takenFrom && (!member.activity || member.activity === item.title) ? `接手自 ${member.takenFrom}` : member.activity));
    const showRightState = !stopText && !handedText;
    const rowMain = (
      <>
        <HarnessMark agentId={member.engine} size="md" />
        <span className="collab-member-copy">
          <span>
            <strong>{memberLabel(member.engine)}</strong>
            {alone ? null : <small>{member.role}</small>}
            {member.takenFrom && !handedText && !stopText ? <small>接手自 {member.takenFrom}</small> : null}
          </span>
          <span className={stopText ? "collab-member-stop" : undefined} title={subline || undefined}>
            {subline}
          </span>
        </span>
        {showRightState ? <span className="collab-state">{row.label}</span> : null}
        {member.sessionKey && !showPrimaryHandoff && !showMoreHandoff ? <ChevronRight size={14} aria-hidden="true" /> : null}
      </>
    );

    const hasInlineControls = showPrimaryHandoff || showMoreHandoff;
    if (!hasInlineControls) {
      if (!member.sessionKey) {
        return (
          <Fragment key={member.name}>
            <div
              className="collab-member is-static"
              data-worker={member.name}
              data-tone={row.tone}
              data-handed={member.handedTo ? "1" : undefined}
            >
              {rowMain}
            </div>
            <ReviewIssues member={member} />
          </Fragment>
        );
      }
      return (
        <Fragment key={member.name}>
          <button
            type="button"
            className="collab-member"
            data-worker={member.name}
            data-tone={row.tone}
            data-handed={member.handedTo ? "1" : undefined}
            aria-label={`${memberLabel(member.engine)}，${alone ? "" : `${member.role}，`}${subline}，${row.label}，查看会话`}
            onClick={(event) => store?.open(item.id, member.name, event.currentTarget)}
          >
            {rowMain}
          </button>
          <ReviewIssues member={member} />
        </Fragment>
      );
    }

    return (
      <Fragment key={member.name}>
        <div
          className="collab-member-row"
          data-worker={member.name}
          data-tone={row.tone}
          data-handed={member.handedTo ? "1" : undefined}
        >
          {member.sessionKey ? (
            <button
              type="button"
              className="collab-member-main"
              aria-label={`${memberLabel(member.engine)}，${alone ? "" : `${member.role}，`}${subline}，查看会话`}
              onClick={(event) => store?.open(item.id, member.name, event.currentTarget)}
            >
              {rowMain}
            </button>
          ) : (
            <div className="collab-member-main is-static">
              {rowMain}
            </div>
          )}
          {showPrimaryHandoff ? (
            <button
              type="button"
              className="collab-handoff-btn"
              onClick={() => openHandoff(member)}
            >
              换人接手
            </button>
          ) : null}
          {showMoreHandoff ? (
            <div className="collab-more-wrap" ref={menuMember === member.name ? menuHostRef : undefined}>
              <button
                type="button"
                className="collab-member-more"
                aria-label={`${memberLabel(member.engine)} 更多操作`}
                aria-haspopup="menu"
                aria-expanded={menuMember === member.name}
                onClick={() => setMenuMember((current) => (current === member.name ? null : member.name))}
              >
                <MoreHorizontal size={16} aria-hidden="true" />
              </button>
              {menuMember === member.name ? (
                <div className="collab-row-menu" role="menu">
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => openHandoff(member)}
                  >
                    换人接手
                  </button>
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
        <ReviewIssues member={member} />
      </Fragment>
    );
  };

  return (
    <section
      className="collab-card"
      id={collaborationAnchor(item.id)}
      data-tone={state.tone}
      data-open={expanded ? "1" : "0"}
      aria-label={`协作：${item.title}`}
    >
      <button
        type="button"
        className="collab-head"
        aria-expanded={expanded}
        onClick={() => setExpanded((current) => !current)}
      >
        <span className="collab-title-text">{item.title}</span>
        <span className="collab-head-meta">
          <span className="collab-state">{state.label}</span>
          <Clock from={item.createdAt} to={item.endedAt} />
        </span>
      </button>

      {showEndedSummaryOnly ? (
        <>
          {showChosenAnswer ? (
            <p className="collab-chosen">
              <Check size={15} className="collab-chosen-icon" aria-hidden="true" />
              <span>你定的：{shownAnswer}</span>
            </p>
          ) : null}
          {outcomeNode}
        </>
      ) : (
        <>
          {expanded ? (
            hasRelay ? (
              <>
                <CollaborationRelayBar
                  steps={item.steps!}
                  members={item.members}
                  ended={!running}
                  expanded={relayExpanded}
                  onExpandAll={() => setRelayExpanded(true)}
                  onOpenMember={(memberName, opener) => store?.open(item.id, memberName, opener)}
                />
                {relayWorkerRows.length > 0 ? (
                  <div className="collab-members collab-members-under-relay">
                    {relayWorkerRows.map(renderMemberRow)}
                  </div>
                ) : null}
              </>
            ) : (
              <div className="collab-members">
                {item.members.map(renderMemberRow)}
              </div>
            )
          ) : null}

          {showChosenAnswer ? (
            <p className="collab-chosen">
              <Check size={15} className="collab-chosen-icon" aria-hidden="true" />
              <span>你定的：{shownAnswer}</span>
            </p>
          ) : null}

          {item.requests.map((request) => (
            <CollaborationRequest key={request.id} request={request} who={nameOf(request.key)} />
          ))}

          {showDecisionBlock ? (
            <div className="collab-decide" role="group" aria-label="等你定">
              <p className="collab-decide-q">{item.question}</p>
              {item.questionId && store?.decide ? (
                <CollaborationDecisionOptions
                  questionId={item.questionId}
                  options={item.options}
                  onSubmit={async (answer) => {
                    await store.decide!({ id: item.id, questionId: item.questionId!, answer });
                    setOptimisticAnswer({ questionId: item.questionId!, text: answer, prevAnswerAt: item.answer?.at });
                  }}
                  onConflict={() => store.reload?.()}
                />
              ) : (
                <div className="collab-ask-actions">
                  <button type="button" data-primary onClick={() => store?.reply?.(item)}>回复</button>
                </div>
              )}
            </div>
          ) : null}

          {running ? (
            expanded ? (
              <div className={`collab-status-row${statusLine ? "" : " is-stop-only"}`}>
                {statusLine ? <p className="collab-line">{statusLine}</p> : null}
                <StopCollaboration item={item} />
              </div>
            ) : statusLine ? (
              <p className="collab-line collab-line-collapsed">{statusLine}</p>
            ) : null
          ) : outcomeNode}
        </>
      )}
      {item.shots?.length && (!running || expanded) ? <CollaborationShots shots={item.shots} /> : null}
      {item.shots?.length && !running && store?.reply ? (
        <button type="button" className="collab-again" onClick={() => store.reply!(item)}>再改改</button>
      ) : null}
      {handoffTarget ? (
        <WorkerHandoffDialog
          target={handoffTarget}
          onClose={() => setHandoffTarget(null)}
          onSuccess={() => {
            store?.reload?.();
          }}
        />
      ) : null}
    </section>
  );
}

/** What is still running, above the composer while its card is out of sight. */
export function CollaborationBar({ items, onOpen }: { items: readonly BotCollaboration[]; onOpen(item: BotCollaboration): void }) {
  const [first] = items;
  if (!first) return null;
  const state = collaborationState(first);
  return <button type="button" className="collab-bar" data-tone={state.tone} onClick={() => onOpen(first)}>
    <span className="collab-marks" aria-hidden="true">{first.members.slice(0, 4).map((member) => <HarnessMark key={member.name} agentId={member.engine} size="sm"/>)}</span>
    <span className="collab-title"><strong>{first.title}</strong><span className="collab-facts">{currentStep(first)}</span></span>
    {items.length > 1 ? <span className="collab-more">还有 {items.length - 1} 件</span> : null}
    <span className="collab-state">{state.label}</span>
    <Clock from={first.createdAt} to={null}/>
  </button>;
}

/** The bar for the open collaborations whose cards the reader cannot see right now. */
export function CollaborationDock({ items, revision, onOpen }: { items: readonly BotCollaboration[]; revision: unknown; onOpen(item: BotCollaboration): void }) {
  const [seen, setSeen] = useState<ReadonlySet<string>>(new Set());
  const ids = items.map((item) => item.id).join("|");
  useEffect(() => {
    setSeen(new Set());
    if (!ids) return;
    const observer = new IntersectionObserver((changes) => setSeen((current) => {
      const next = new Set(current);
      for (const change of changes) {
        const id = (change.target as HTMLElement).id;
        if (change.isIntersecting) next.add(id); else next.delete(id);
      }
      return next;
    }), { threshold: 0.35 });
    for (const id of ids.split("|")) {
      const card = document.getElementById(collaborationAnchor(id));
      if (card) observer.observe(card);
    }
    return () => observer.disconnect();
  }, [ids, revision]);
  // The first observation comes a frame later; until then a card on screen would flash its bar.
  const [ready, setReady] = useState(false);
  useEffect(() => { const timer = window.setTimeout(() => setReady(true), 400); return () => window.clearTimeout(timer); }, []);
  return ready ? <CollaborationBar items={items.filter((item) => !seen.has(collaborationAnchor(item.id)))} onOpen={onOpen}/> : null;
}

export { activeMemberName };
