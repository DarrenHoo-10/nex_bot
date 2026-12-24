// One card per collaboration, updated in place: who is on it, what each is doing, and anything the user must decide.
import { Fragment, useEffect, useState } from "react";
import { Check, ChevronDown, ChevronRight, Square } from "lucide-react";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import { parseCliKey, type CliRequestView } from "../../../shared/cli-agents";
import { userErrorText } from "../../lib/http-errors";
import {
  collaborationOpen, collaborationState, currentStep, elapsed, MEMBER_LABEL, memberState, requestChoices, requestDetail, requestTitle, reviewRounds, useCollaborations, type RequestChoice,
} from "../bot-collaborations";
import { PermissionDetailBody } from "../cli-agents/RequestCard";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import { usePhoneWidth } from "../cli-agents/use-phone-width";
import { parsePermissionDetail } from "../cli-agents/waiting-queue";
import { ReviewIssues } from "./ReviewIssues";
import "./bot-collaboration.css";

export const collaborationAnchor = (id: string) => `collaboration-${id}`;

function Clock({ from, to }: { from: number; to: number | null }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (to !== null) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [to]);
  return <time className="collab-clock">{elapsed((to ?? now) - from)}</time>;
}

export function CollaborationRequest({ request, who }: { request: CliRequestView; who?: string }) {
  const store = useCollaborations();
  const phone = usePhoneWidth();
  // The choice stays marked until Core drops the request, so nothing jumps back between the click and the next refresh.
  const [chosen, setChosen] = useState<string>(), [error, setError] = useState("");
  const isPermission = request.kind === "permission";
  const parsedPerm = isPermission
    ? parsePermissionDetail(request.tool, request.summary, request.detail, parseCliKey(request.key)?.engine)
    : null;
  const incompletePerm = Boolean(parsedPerm && parsedPerm.result !== "full");
  const choices = phone && isPermission ? undefined : requestChoices(request);
  const detail = isPermission ? undefined : requestDetail(request);
  const run = async (choice: RequestChoice) => {
    setChosen(choice.label);
    setError("");
    try { await store?.answer(request, choice.decision, choice.answers); }
    catch (failure) { setError(userErrorText(failure, "没有提交成功，请再试一次")); setChosen(undefined); }
  };
  const openAction = (opener: HTMLElement) => {
    if (phone && isPermission && store?.openRequest) {
      store.openRequest(request, opener);
    } else {
      store?.openSession?.(request.key);
    }
  };
  return <div className="collab-ask" role="group" aria-label={`${who ?? "助手"} 等你决定`}>
    <strong>{who ? <span>{who}</span> : null}{requestTitle(request)}</strong>
    {!phone && parsedPerm ? (
      <div className="collab-ask-body">
        <PermissionDetailBody parsed={parsedPerm} resetKey={request.id} />
      </div>
    ) : detail ? <pre>{detail}</pre> : null}
    <div className="collab-ask-actions">
      {choices ? (
        <>
          {choices.map((choice) => <button type="button" key={choice.label} title={choice.hint} disabled={chosen !== undefined} data-chosen={chosen === choice.label || undefined} data-primary={choice.primary || undefined} onClick={() => void run(choice)}>{chosen === choice.label ? <Check size={14} aria-hidden="true"/> : null}{choice.label}</button>)}
          {incompletePerm ? <button type="button" data-primary onClick={(e) => openAction(e.currentTarget)}>打开会话</button> : null}
        </>
      ) : (
        <button type="button" data-primary onClick={(e) => openAction(e.currentTarget)}>去处理</button>
      )}
    </div>
    {error ? <p role="alert">{error}</p> : null}
  </div>;
}

function StopCollaboration({ item }: { item: BotCollaboration }) {
  const store = useCollaborations();
  const [asking, setAsking] = useState(false), [busy, setBusy] = useState(false), [error, setError] = useState("");
  const stop = async () => {
    setBusy(true);
    setError("");
    try { await store?.stop(item.id); }
    catch (failure) { setError(userErrorText(failure, "没有停下来，请再试一次")); }
    finally { setBusy(false); setAsking(false); }
  };
  return <div className="collab-stop">
    {error ? <span role="alert">{error}</span> : null}
    {asking ? <><span>{item.members.length > 1 ? "停下所有成员？" : "停下来？"}</span><button type="button" disabled={busy} onClick={() => setAsking(false)}>不停</button><button type="button" data-danger autoFocus disabled={busy} onClick={() => void stop()}>{busy ? "正在停止…" : "停止"}</button></>
      : <button type="button" onClick={() => setAsking(true)}><Square size={10} fill="currentColor" strokeWidth={0} aria-hidden="true"/>停止</button>}
  </div>;
}

export function BotCollaborationCard({ item }: { item: BotCollaboration }) {
  const store = useCollaborations();
  const running = collaborationOpen(item), alone = item.members.length === 1;
  const [expanded, setExpanded] = useState(running);
  useEffect(() => { setExpanded(running); }, [running]);
  const state = collaborationState(item);
  const waiting = new Set(item.requests.map((request) => request.key as string));
  const rounds = reviewRounds(item);
  const facts = [item.changes?.files ? `${item.changes.files} 个文件` : "", rounds ? `审查 ${rounds} 轮` : ""].filter(Boolean).join(" · ");
  const outcome = facts ? <span className="collab-facts">{facts}{item.changes?.additions || item.changes?.deletions ? <> <ins>+{item.changes.additions}</ins> <del>−{item.changes.deletions}</del></> : null}</span> : null;
  const nameOf = (key: string) => {
    const member = item.members.find((entry) => entry.sessionKey === key);
    return member ? MEMBER_LABEL[member.engine] : undefined;
  };
  return <section className="collab-card" id={collaborationAnchor(item.id)} data-tone={state.tone} data-open={expanded ? "1" : "0"} aria-label={`协作：${item.title}`}>
    <button type="button" className="collab-head" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
      <span className="collab-title"><strong>{item.title}</strong>{expanded ? null : running ? <span className="collab-facts">{currentStep(item)}</span> : outcome}</span>
      {expanded ? null : <span className="collab-marks" aria-hidden="true">{item.members.slice(0, 5).map((member) => <HarnessMark key={member.name} agentId={member.engine} size="sm"/>)}</span>}
      <span className="collab-state">{state.label}</span>
      <Clock from={item.createdAt} to={item.endedAt}/>
      <ChevronDown size={15} aria-hidden="true"/>
    </button>
    {expanded ? <div className="collab-members">
      {item.members.map((member) => {
        const own = memberState(member, !!member.sessionKey && waiting.has(member.sessionKey), alone);
        // While a review waits for a ruling, the lead is the one working on it.
        const row = member.lead && own.tone === "run" && item.members.some((entry) => entry.phase === "needs_decision") ? { label: "裁决中", tone: "run" } : own;
        return <Fragment key={member.name}><button type="button" className="collab-member" data-tone={row.tone} disabled={!member.sessionKey}
          aria-label={`${MEMBER_LABEL[member.engine]}，${alone ? "" : `${member.role}，`}${member.activity}，${row.label}，查看会话`} onClick={() => store?.open(item.id, member.name)}>
          <HarnessMark agentId={member.engine} size="md"/>
          <span className="collab-member-copy"><span><strong>{MEMBER_LABEL[member.engine]}</strong>{alone ? null : <small>{member.role}</small>}</span><span>{member.activity}</span></span>
          <span className="collab-state">{row.label}</span>
          <ChevronRight size={14} aria-hidden="true"/>
        </button><ReviewIssues member={member}/></Fragment>;
      })}
    </div> : null}
    {item.requests.map((request) => <CollaborationRequest key={request.id} request={request} who={nameOf(request.key)}/>)}
    {item.status === "needs_user" && item.question && !item.requests.length ? <div className="collab-ask"><strong>{item.question}</strong>
      <div><button type="button" data-primary onClick={() => store?.reply?.(item)}>回复</button></div></div> : null}
    {expanded ? running ? <StopCollaboration item={item}/> : outcome ? <p className="collab-foot">{outcome}</p> : null : null}
  </section>;
}

/** What is still running, above the composer while its card is out of sight. */
export function CollaborationBar({ items, onOpen }: { items: readonly BotCollaboration[]; onOpen(item: BotCollaboration): void }) {
  const [first] = items;
  if (!first) return null;
  const state = collaborationState(first);
  return <button type="button" className="collab-bar" data-tone={state.tone} onClick={() => onOpen(first)}>
    <span className="collab-marks" aria-hidden="true">{first.members.slice(0, 4).map((member) => <HarnessMark key={member.name} agentId={member.engine} size="sm"/>)}</span>
    <span className="collab-title"><strong>{first.title}</strong><span className="collab-facts">{currentStep(first)}</span></span>
    {items.length > 1 ? <span className="collab-more">还有 {items.length - 1} 个</span> : null}
    <span className="collab-state">{state.tone === "wait" ? "去决定" : state.label}</span>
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
