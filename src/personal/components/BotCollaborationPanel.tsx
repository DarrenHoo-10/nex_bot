// The live session of one member of a collaboration, beside the chat. Writing here takes over that session.
import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { ArrowUp, ArrowUpRight, X } from "lucide-react";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import type { CliItem, CliSessionKey } from "../../../shared/cli-agents";
import { userErrorText } from "../../lib/http-errors";
import { RichText } from "../AgentDesktop";
import { collaborationOpen, MEMBER_LABEL, memberState } from "../bot-collaborations";
import { fetchItems, sendMessage } from "../cli-agents/api";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import { CollaborationRequest } from "./BotCollaborationCard";

const line = (text: string) => text.replace(/\s+/g, " ").trim().slice(0, 160);

export function BotCollaborationPanel({ item, member: selected, select, openSession, close }: {
  item: BotCollaboration; member: string; select(name: string): void; openSession(key: CliSessionKey): void; close(): void;
}) {
  const member = item.members.find((entry) => entry.name === selected) ?? item.members[0];
  const key = member?.sessionKey ?? null, live = collaborationOpen(item);
  const [loaded, setLoaded] = useState<{ key: string; items: CliItem[] }>();
  const [error, setError] = useState(""), [draft, setDraft] = useState(""), [sending, setSending] = useState(false), [nonce, setNonce] = useState(0);
  const body = useRef<HTMLDivElement>(null), following = useRef(true), imeEndedAt = useRef(0);
  useEffect(() => { setDraft(""); setError(""); following.current = true; }, [key]);
  useEffect(() => {
    if (!key) return;
    const controller = new AbortController();
    let timer: number | undefined;
    const load = async () => {
      try {
        const page = await fetchItems(key, undefined, controller.signal);
        if (controller.signal.aborted) return;
        setLoaded({ key, items: page.items });
        setError("");
      } catch (failure) {
        if (!controller.signal.aborted) setError(userErrorText(failure, "读取失败"));
      }
      if (!controller.signal.aborted && live) timer = window.setTimeout(() => void load(), document.hidden ? 15_000 : 2500);
    };
    void load();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [key, live, nonce]);
  const items = loaded?.key === key ? loaded?.items.filter((entry) => entry.kind !== "thinking" && entry.kind !== "turn") : undefined;
  useLayoutEffect(() => {
    if (following.current && body.current) body.current.scrollTop = body.current.scrollHeight;
  }, [items?.length, items?.at(-1)]);
  if (!member) return null;
  const waiting = item.requests.filter((request) => request.key === key);
  const state = memberState(member, waiting.length > 0);
  const send = async (event?: FormEvent) => {
    event?.preventDefault();
    const text = draft.trim();
    if (!text || !key || sending) return;
    setSending(true);
    setError("");
    try {
      await sendMessage(key, text, { requestId: crypto.randomUUID() });
      setDraft("");
      following.current = true;
      setNonce((n) => n + 1);
    } catch (failure) { setError(userErrorText(failure, "发送失败")); }
    finally { setSending(false); }
  };
  return <>
    <div className="collab-panel-tabs">
      <div role="tablist" aria-label="协作成员">
        {item.members.map((entry) => <button type="button" role="tab" key={entry.name} aria-selected={entry === member} onClick={() => select(entry.name)}><HarnessMark agentId={entry.engine} size="sm"/>{MEMBER_LABEL[entry.engine]}</button>)}
      </div>
      <button type="button" className="icon-button" aria-label="关闭" onClick={close}><X size={17}/></button>
    </div>
    <div className="collab-panel-head" data-tone={state.tone}>
      <div><strong>{MEMBER_LABEL[member.engine]} · {member.role}</strong><span>{member.activity}</span></div>
      <span className="collab-state">{state.label}</span>
      {key ? <button type="button" className="icon-button" aria-label="打开完整会话" title="打开完整会话" onClick={() => openSession(key)}><ArrowUpRight size={16}/></button> : null}
    </div>
    <div className="collab-panel-body" ref={body} onScroll={(event) => { const el = event.currentTarget; following.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40; }}>
      {!key ? <p className="muted">还没开始</p> : !items ? error ? null : <p className="muted">正在载入…</p> : items.map((entry) =>
        entry.kind === "tool" ? <div className="collab-step" key={entry.id} data-status={entry.status}><strong>{entry.name}</strong><span title={line(entry.input)}>{line(entry.input)}</span></div>
        : entry.kind === "user" ? <div className="collab-said" key={entry.id}>{entry.text.length > 600 ? `${entry.text.slice(0, 600)}…` : entry.text}</div>
        : entry.kind === "assistant" ? <div className="collab-prose" key={entry.id}><RichText value={entry.text}/></div>
        : entry.kind === "notice" ? <p className="muted" key={entry.id}>{line(entry.text)}</p> : null)}
      {waiting.map((request) => <CollaborationRequest key={request.id} request={request}/>)}
    </div>
    {error ? <p className="collab-panel-error" role="alert">{error}</p> : null}
    {key ? <form className="collab-takeover" onSubmit={(event) => void send(event)}>
      <textarea rows={1} value={draft} aria-label={`直接对 ${MEMBER_LABEL[member.engine]} 说`} placeholder={`直接对 ${MEMBER_LABEL[member.engine]} 说…`} onChange={(event) => setDraft(event.target.value)}
        onCompositionEnd={() => { imeEndedAt.current = Date.now(); }}
        onKeyDown={(event) => { if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150) return; event.preventDefault(); void send(); }}/>
      <button className="send" aria-label="发送" disabled={!draft.trim() || sending}><ArrowUp size={17}/></button>
    </form> : null}
  </>;
}
