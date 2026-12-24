// The live session of one member of a collaboration, beside the chat. Writing here speaks to that session directly.
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { ArrowDown, ArrowUp, ArrowUpRight, ChevronDown, X } from "lucide-react";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import type { CliErrorCode, CliItem, CliSessionKey } from "../../../shared/cli-agents";
import { userErrorText } from "../../lib/http-errors";
import { RichText } from "../AgentDesktop";
import { collaborationOpen, MEMBER_LABEL, memberState, panelEntries, type PanelEntry } from "../bot-collaborations";
import { CliApiError, fetchItems, sendMessage } from "../cli-agents/api";
import { HarnessMark } from "../cli-agents/tokendance/HarnessMark";
import { CollaborationRequest } from "./BotCollaborationCard";

/** Refusals that only mean "not in the middle of this round". */
const QUEUE_INSTEAD: ReadonlySet<CliErrorCode> = new Set<CliErrorCode>(["busy", "turn_changed", "conflict"]);

function Steps({ entry }: { entry: Extract<PanelEntry, { kind: "steps" }> }) {
  const last = entry.steps.at(-1)!, single = entry.steps.length === 1;
  const row = (step: typeof last) => <span className="collab-step" key={step.id} data-failed={step.failed || undefined}><strong>{step.name}</strong><span title={step.input}>{step.input}</span></span>;
  if (single) return <div className="collab-steps">{row(last)}</div>;
  return <details className="collab-steps"><summary>{row(last)}<span>{entry.steps.length} 步</span><ChevronDown size={13} aria-hidden="true"/></summary>{entry.steps.slice(0, -1).map(row)}</details>;
}

export function BotCollaborationPanel({ item, member: selected, select, openSession, close }: {
  item: BotCollaboration; member: string; select(name: string): void; openSession(key: CliSessionKey): void; close(): void;
}) {
  const member = item.members.find((entry) => entry.name === selected) ?? item.members[0];
  const key = member?.sessionKey ?? null, live = collaborationOpen(item), alone = item.members.length === 1;
  const [loaded, setLoaded] = useState<{ key: string; items: CliItem[] }>();
  const [error, setError] = useState(""), [nonce, setNonce] = useState(0), [away, setAway] = useState(false);
  // One unsent draft per member: looking at another Agent must not lose what was typed.
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [sent, setSent] = useState<Array<{ key: string; id: string; text: string; after: number; error?: string; queued?: boolean }>>([]);
  const body = useRef<HTMLDivElement>(null), following = useRef(true), imeEndedAt = useRef(0);
  const draft = key ? drafts[key] ?? "" : "";
  const setDraft = (text: string) => { if (key) setDrafts((all) => ({ ...all, [key]: text })); };
  useEffect(() => { setError(""); setAway(false); following.current = true; }, [key]);
  useEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing || event.defaultPrevented) return;
      const target = event.target as HTMLElement | null;
      // Escape in the main composer belongs to it.
      if (target?.closest?.("input, textarea") && !target.closest(".collab-panel")) return;
      close();
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [close]);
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
        if (!controller.signal.aborted) setError(userErrorText(failure, "暂时读不到这个会话"));
      }
      if (!controller.signal.aborted && live) timer = window.setTimeout(() => void load(), document.hidden ? 15_000 : 2000);
    };
    void load();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [key, live, nonce]);
  const items = loaded?.key === key ? loaded?.items : undefined;
  const entries = useMemo(() => items ? panelEntries(items) : undefined, [items]);
  // A message sent here shows at once and gives way to the session's own record of it.
  const echoes = sent.filter((entry) => entry.key === key && !items?.some((row) => row.kind === "user" && row.ts >= entry.after - 5000 && row.text.includes(entry.text)));
  const waiting = item.requests.filter((request) => request.key === key);
  const count = (entries?.length ?? 0) + echoes.length + waiting.length;
  useLayoutEffect(() => {
    if (following.current && body.current) body.current.scrollTop = body.current.scrollHeight;
  }, [count, items]);
  if (!member) return null;
  const state = memberState(member, waiting.length > 0, alone);
  const deliver = async (target: string, id: string, text: string) => {
    const status = item.members.find((entry) => entry.sessionKey === target)?.status;
    try {
      // The workbench contract needs both ids. Each attempt, including a retry, is a new send.
      const attempt = async (delivery: "send" | "steer" | "queue") => {
        try {
          const outcome = await sendMessage(target as CliSessionKey, text, { delivery, clientMessageId: crypto.randomUUID(), requestId: crypto.randomUUID() });
          return outcome.errorCode ?? (outcome.status === "failed" ? "unknown" : undefined);
        } catch (failure) {
          if (failure instanceof CliApiError && failure.code && QUEUE_INSTEAD.has(failure.code)) return failure.code;
          throw failure;
        }
      };
      // An Agent at work hears it in this round. One that cannot take it now, such as while it waits for an answer, gets it next.
      let refused = await attempt(status === "running" || status === "waiting" ? "steer" : "send"), queued = false;
      if (refused && QUEUE_INSTEAD.has(refused)) { refused = await attempt("queue"); queued = !refused; }
      if (refused) throw new Error("没有发出去");
      if (queued) setSent((all) => all.map((entry) => entry.id === id ? { ...entry, queued } : entry));
      setNonce((n) => n + 1);
    } catch (failure) {
      const problem = userErrorText(failure, "没有发出去");
      setSent((all) => all.map((entry) => entry.id === id ? { ...entry, error: problem } : entry));
    }
  };
  const send = (event?: FormEvent) => {
    event?.preventDefault();
    const text = draft.trim();
    if (!text || !key) return;
    const id = crypto.randomUUID();
    setSent((all) => [...all, { key, id, text, after: Date.now() }]);
    setDraft("");
    following.current = true;
    void deliver(key, id, text);
  };
  const again = (id: string) => {
    const entry = sent.find((row) => row.id === id);
    if (!entry) return;
    setSent((all) => all.map((row) => row.id === id ? { ...row, error: undefined } : row));
    void deliver(entry.key, id, entry.text);
  };
  const latest = () => {
    following.current = true;
    body.current?.scrollTo({ top: body.current.scrollHeight, behavior: "smooth" });
  };
  const name = MEMBER_LABEL[member.engine];
  return <>
    <div className="collab-panel-tabs">
      {alone ? <strong>{item.title}</strong> : <div role="tablist" aria-label="协作成员" onKeyDown={(event) => {
        if (event.key !== "ArrowRight" && event.key !== "ArrowLeft") return;
        const at = item.members.indexOf(member), next = item.members[(at + (event.key === "ArrowRight" ? 1 : item.members.length - 1)) % item.members.length];
        select(next.name);
        (event.currentTarget.querySelector(`[data-member="${CSS.escape(next.name)}"]`) as HTMLElement | null)?.focus();
      }}>
        {item.members.map((entry) => <button type="button" role="tab" key={entry.name} data-member={entry.name} data-wait={item.requests.some((request) => request.key === entry.sessionKey) || undefined}
          tabIndex={entry === member ? 0 : -1} aria-selected={entry === member} onClick={() => select(entry.name)}><HarnessMark agentId={entry.engine} size="sm"/>{MEMBER_LABEL[entry.engine]}</button>)}
      </div>}
      <button type="button" className="icon-button" aria-label="关闭" title="关闭（Esc）" onClick={close}><X size={17}/></button>
    </div>
    <div className="collab-panel-head" data-tone={state.tone}>
      <div><strong>{name}{alone ? "" : ` · ${member.role}`}</strong><span>{member.activity}</span></div>
      <span className="collab-state">{state.label}</span>
      {key ? <button type="button" className="icon-button" aria-label="在 Agent 区打开" title="在 Agent 区打开" onClick={() => openSession(key)}><ArrowUpRight size={16}/></button> : null}
    </div>
    <div className="collab-panel-stage">
      <div className="collab-panel-body" ref={body} tabIndex={0} aria-label={`${name} 的会话`} onScroll={(event) => {
        const el = event.currentTarget, distance = el.scrollHeight - el.scrollTop - el.clientHeight;
        following.current = distance < 40;
        setAway(distance > 160);
      }}>
        {!key ? <p className="collab-quiet">还没开始</p> : !entries ? error ? null : <p className="collab-quiet">正在载入…</p> : !entries.length && !echoes.length ? <p className="collab-quiet">还没有内容</p> : entries.map((entry) =>
          entry.kind === "steps" ? <Steps key={entry.id} entry={entry}/>
          : entry.kind === "said" ? <div className="collab-said" key={entry.id}>{entry.text.length > 800 ? `${entry.text.slice(0, 800)}…` : entry.text}</div>
          : entry.kind === "event" ? <div className="collab-event" key={entry.id}><strong>{entry.title}</strong>{entry.text ? <span>{entry.text}</span> : null}</div>
          : <div className="collab-prose" key={entry.id}><RichText value={entry.text}/></div>)}
        {echoes.map((entry) => <div className="collab-said" key={entry.id} data-pending={!entry.error || undefined}>{entry.text}{entry.error ? <small role="alert">{entry.error}<button type="button" onClick={() => again(entry.id)}>重试</button></small> : entry.queued ? <small className="is-queued">这一轮结束后送达</small> : null}</div>)}
        {waiting.map((request) => <CollaborationRequest key={request.id} request={request}/>)}
        {state.tone === "run" && entries ? <div className="collab-live" role="status"><span className="processing-dots" aria-hidden="true"><span/><span/><span/></span>{member.activity}</div> : null}
      </div>
      {away ? <button type="button" className="collab-latest" aria-label="回到最新" onClick={latest}><ArrowDown size={15}/></button> : null}
    </div>
    {error ? <p className="collab-panel-error" role="alert">{error}</p> : null}
    {key ? <form className="collab-takeover" onSubmit={send}>
      <textarea rows={1} value={draft} aria-label={`直接对 ${name} 说`} placeholder={`直接对 ${name} 说…`} onChange={(event) => setDraft(event.target.value)}
        onCompositionEnd={() => { imeEndedAt.current = Date.now(); }}
        onKeyDown={(event) => { if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150) return; event.preventDefault(); send(); }}/>
      <button className="send" aria-label="发送" disabled={!draft.trim()}><ArrowUp size={17}/></button>
    </form> : null}
  </>;
}
