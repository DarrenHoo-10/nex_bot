// One card per collaboration, updated in place: who is on it, what each is doing, and anything the user must decide.
import { useEffect, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import type { CliRequestView } from "../../../shared/cli-agents";
import { userErrorText } from "../../lib/http-errors";
import { collaborationOpen, collaborationState, elapsed, MEMBER_LABEL, memberState, requestChoices, requestTitle, useCollaborations } from "../bot-collaborations";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import "./bot-collaboration.css";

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
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const choices = requestChoices(request);
  const run = async (choice: NonNullable<typeof choices>[number]) => {
    setBusy(true);
    setError("");
    try { await store?.answer(request, choice.decision, choice.answers); }
    catch (failure) { setError(userErrorText(failure, "没有提交成功")); setBusy(false); }
  };
  return <div className="collab-ask" role="group" aria-label={`${who ?? "Agent"} 等你决定`}>
    <strong>{who ? <span>{who}</span> : null}{requestTitle(request)}</strong>
    {request.kind === "permission" && request.detail ? <pre>{request.detail.slice(0, 600)}</pre> : null}
    <div>
      {choices ? choices.map((choice) => <button type="button" key={choice.label} disabled={busy} data-primary={choice.primary || undefined} onClick={() => void run(choice)}>{choice.label}</button>)
        : <button type="button" data-primary onClick={() => store?.openSession?.(request.key)}>去处理</button>}
    </div>
    {error ? <p role="alert">{error}</p> : null}
  </div>;
}

export function BotCollaborationCard({ item, selected }: { item: BotCollaboration; selected?: string }) {
  const store = useCollaborations();
  const running = collaborationOpen(item);
  const [expanded, setExpanded] = useState(running);
  useEffect(() => { setExpanded(running); }, [running]);
  const state = collaborationState(item);
  const waiting = new Set(item.requests.map((request) => request.key as string));
  const rounds = Math.max(0, ...item.members.filter((member) => member.findings !== undefined).map((member) => member.round));
  const facts = [
    item.changes ? `${item.changes.files} 个文件` : "",
    rounds ? `审查 ${rounds} 轮` : "",
  ].filter(Boolean);
  const nameOf = (key: string) => {
    const member = item.members.find((entry) => entry.sessionKey === key);
    return member ? MEMBER_LABEL[member.engine] : undefined;
  };
  return <section className="collab-card" data-tone={state.tone} data-open={expanded ? "1" : "0"} aria-label={`协作：${item.title}`}>
    <button type="button" className="collab-head" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
      <span className="collab-title"><strong>{item.title}</strong>
        {expanded ? null : <span className="collab-facts">{facts.join(" · ")}{item.changes ? <> <ins>+{item.changes.additions}</ins> <del>−{item.changes.deletions}</del></> : null}</span>}
      </span>
      {expanded ? null : <span className="collab-marks" aria-hidden="true">{item.members.slice(0, 5).map((member) => <HarnessMark key={member.name} agentId={member.engine} size="sm"/>)}</span>}
      <span className="collab-state">{state.label}</span>
      <Clock from={item.createdAt} to={item.endedAt}/>
      <ChevronDown size={15} aria-hidden="true"/>
    </button>
    {expanded ? <div className="collab-members">
      {item.members.map((member) => {
        const row = memberState(member, !!member.sessionKey && waiting.has(member.sessionKey));
        return <button type="button" className="collab-member" key={member.name} data-tone={row.tone} aria-pressed={selected === member.name} disabled={!member.sessionKey}
          aria-label={`${MEMBER_LABEL[member.engine]}，${member.role}，${member.activity}，${row.label}`} onClick={() => store?.open(item.id, member.name)}>
          <HarnessMark agentId={member.engine} size="md"/>
          <span className="collab-member-copy"><span><strong>{MEMBER_LABEL[member.engine]}</strong><small>{member.role}</small></span><span>{member.activity}</span></span>
          <span className="collab-state">{row.label}</span>
          <ChevronRight size={14} aria-hidden="true"/>
        </button>;
      })}
    </div> : null}
    {item.requests.map((request) => <CollaborationRequest key={request.id} request={request} who={nameOf(request.key)}/>)}
    {item.status === "needs_user" && item.question ? <div className="collab-ask"><strong>{item.question}</strong></div> : null}
    {expanded && !running && facts.length ? <p className="collab-foot">{facts.join(" · ")}{item.changes ? <> <ins>+{item.changes.additions}</ins> <del>−{item.changes.deletions}</del></> : null}</p> : null}
  </section>;
}
