// One group's conversation. It uses the private chat's transcript and composer styles; only the member strip,
// the names above replies and the inline @ menu are its own.
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type RefObject } from "react";
import { ArrowDown, ArrowUp, AtSign, Check, ChevronLeft, Copy, CornerUpLeft, FileText, MoreHorizontal, Plus, Square, X } from "lucide-react";
import type { BotCollaboration } from "../../shared/bot-collaboration";
import type { GroupDelivery, GroupFile, GroupHistory, GroupMessage } from "../../shared/personal-groups";
import { useTranscriptScroll } from "../lib/bottom-follow";
import { userErrorText } from "../lib/http-errors";
import { RichText } from "./AgentDesktop";
import { str, type RecordRow } from "./api";
import { useComposerAutosize } from "./cli-agents/composer-autosize";
import { activeMemberName, openCollaborations, useCollaborations } from "./bot-collaborations";
import { AgentAvatar } from "./components/AgentAvatar";
import { BotCollaborationCard, collaborationAnchor, CollaborationDock } from "./components/BotCollaborationCard";
import { ImageLightbox } from "./components/ImageLightbox";
import { messageActionTarget, MessageSelectionBar, SelectableMessage, useMessageActions } from "./components/MessageSelection";
import { DictationButton } from "./dictation/DictationButton";
import { groupApi, GroupAvatar, refreshGroups, useGroupData, type Input } from "./GroupContacts";
import { applyMention, mentionedMembers, mentionQuery } from "./group-mentions";
import { PRIVACY_CHANGE } from "./workspace-sync";

const MAX_FILES = 5;
const MAX_FILE_BYTES = 25 * 1024 * 1024;
const JOIN_MS = 5 * 60_000;
/** Deliveries a member is still working on, or that wait for the user. */
const OPEN = ["queued", "running", "paused", "needs_reconciliation", "awaiting_approval", "waiting"];
const WORKING = ["queued", "running"];
const stuckLabels: Record<string, string> = {
  paused: "已暂停",
  needs_reconciliation: "结果待核对",
  awaiting_approval: "等你批准",
  waiting: "等待汇总",
};

interface Outgoing {
  clientId: string;
  message: GroupMessage;
  body: Input;
  /** Core's message ID once accepted; the copy goes away when the history holds it. */
  sentId?: string;
  error?: string;
}

function dataOf(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",")[1] ?? "");
    reader.onerror = () => reject(new Error("读取文件失败"));
    reader.readAsDataURL(file);
  });
}

const isImage = (name: string) => /\.(?:png|jpe?g|gif|webp|avif)$/i.test(name);
const saveFile = (url: string, name: string) => {
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
};
async function fetchGroupFile(groupId: string, id: string): Promise<string> {
  const result = await groupApi<{ data: string; mime: string }>("file", { groupId, attachmentId: id });
  return URL.createObjectURL(new Blob([Uint8Array.from(atob(result.data), (ch) => ch.charCodeAt(0))], { type: result.mime }));
}

/** A picture is shown in the conversation; any other file, or a picture that cannot be read, is a card to save. */
function GroupAttachment({ groupId, file, disabled, onError }: { groupId: string; file: GroupFile; disabled: boolean; onError(message: string): void }) {
  const picture = isImage(file.name) && !disabled;
  const holder = useRef<HTMLButtonElement>(null);
  const [url, setUrl] = useState(""), [failed, setFailed] = useState(false), [zoomed, setZoomed] = useState(false);
  useEffect(() => {
    const element = holder.current;
    if (!picture || !element) return;
    let closed = false, made = "";
    const observer = new IntersectionObserver((changes) => {
      if (!changes.some((change) => change.isIntersecting)) return;
      observer.disconnect();
      void fetchGroupFile(groupId, file.id).then((next) => { made = next; if (closed) URL.revokeObjectURL(next); else setUrl(next); }).catch(() => { if (!closed) setFailed(true); });
    }, { rootMargin: "400px" });
    observer.observe(element);
    return () => { closed = true; observer.disconnect(); if (made) URL.revokeObjectURL(made); };
  }, [groupId, file.id, picture]);
  const save = async () => {
    try {
      const target = url || await fetchGroupFile(groupId, file.id);
      saveFile(target, file.name);
      if (!url) setTimeout(() => URL.revokeObjectURL(target), 30_000);
    } catch (failure) { onError(userErrorText(failure, "下载失败")); }
  };
  if (picture && !failed) return <>
    <button type="button" ref={holder} className="group-picture" aria-label={`查看图片 ${file.name}`} disabled={!url} onClick={() => setZoomed(true)}>{url ? <img src={url} alt={file.name} onError={() => setFailed(true)}/> : null}</button>
    {zoomed && url ? <ImageLightbox src={url} alt={file.name} onClose={() => setZoomed(false)}/> : null}
  </>;
  return <button type="button" className="message-file-card" title={file.name} disabled={disabled} onClick={() => void save()}><FileText size={15}/><span className="message-file-name">{file.name}</span></button>;
}

/** How long a member has been at it. Short waits need no number. */
function Waiting({ since }: { since: number }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => { const timer = window.setInterval(() => setNow(Date.now()), 15_000); return () => window.clearInterval(timer); }, []);
  const minutes = Math.floor((now - since) / 60_000);
  return since && minutes >= 1 ? <> · 已等 {minutes >= 60 ? `${Math.floor(minutes / 60)} 小时` : `${minutes} 分钟`}</> : null;
}

const clock = (at: number) => at ? new Date(at).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" }) : "";
function dayOf(at: number): string {
  if (!at) return "";
  const date = new Date(at), today = new Date();
  if (date.toDateString() === today.toDateString()) return "今天";
  today.setDate(today.getDate() - 1);
  if (date.toDateString() === today.toDateString()) return "昨天";
  return date.toLocaleDateString("zh-CN", { month: "long", day: "numeric" });
}
function joins(previous: GroupMessage | undefined, message: GroupMessage): boolean {
  if (!previous || previous.senderId !== message.senderId || !message.createdAt) return false;
  const gap = message.createdAt - previous.createdAt;
  return gap >= 0 && gap <= JOIN_MS && dayOf(previous.createdAt) === dayOf(message.createdAt);
}

export function GroupChat({ id, focus, jumpCollab, onConsumedJumpCollab, bots, initial, menu, edit, work, reply }: {
  id: string;
  /** The Agents this group put to work. */
  work: readonly BotCollaboration[];
  /** Set here so a card can bring the Bot's question to the composer. */
  reply: RefObject<(item: BotCollaboration) => void>;
  jumpCollab?: { id: string; groupId: string; member: string; nonce: number } | null;
  onConsumedJumpCollab?(): void;
  focus?: number;
  bots: RecordRow[];
  initial: string;
  menu(): void;
  edit(group: GroupHistory["group"]): void;
}) {
  const [before, setBefore] = useState<number | undefined>(focus ? focus + 1 : undefined);
  const [olderPages, setOlderPages] = useState<GroupMessage[]>([]);
  const [olderHasMore, setOlderHasMore] = useState<boolean | null>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [outgoing, setOutgoing] = useState<Outgoing[]>([]);
  const [selection, setSelection] = useState<Set<string> | null>(null);
  const [deleted, setDeleted] = useState<string[]>([]);
  const [quote, setQuote] = useState<GroupMessage>();
  const [copied, setCopied] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const store = useCollaborations();
  const [live, setLive] = useState(false);
  const [sendPin, setSendPin] = useState(0);
  const { active: actionMessage, toggle: toggleActions } = useMessageActions(id, !!selection);
  const { data, error: loadError } = useGroupData<GroupHistory>("history", { groupId: id, before },
    { keepPreviousData: true, interval: live ? 1500 : 5000 });
  const scrollRef = useRef<HTMLDivElement>(null), contentRef = useRef<HTMLDivElement>(null);
  // The transcript exists only once the group has loaded; watching starts then, so late pictures and cards keep the end in view.
  const scroll = useTranscriptScroll({ scrollRef, contentRef, observeKey: data ? id : "" });
  const controlOp = useRef<{ digest: string; key: string } | null>(null);
  const sending = useRef(Promise.resolve());
  // The newest message when the reader scrolled up; anything later from a member is announced on the pill.
  const [awayFrom, setAwayFrom] = useState<number>();
  const mention = useRef<(bot: RecordRow) => void>(() => {});
  const composer = useRef<HTMLTextAreaElement>(null);
  const [consent, setConsent] = useState<boolean>();

  const newest = useCallback(() => {
    setBefore(undefined);
    setOlderPages([]);
    setOlderHasMore(null);
  }, []);
  useEffect(() => {
    setBefore(focus ? focus + 1 : undefined);
    setOlderPages([]);
    setOlderHasMore(null);
  }, [focus]);

  const olderRef = useRef(olderPages);
  olderRef.current = olderPages;
  useEffect(() => {
    let closed = false;
    // The latest page reloads by itself. Earlier pages are read again behind the current ones.
    const withdrawn = (event: Event) => {
      const ids = (event as CustomEvent<string[]>).detail;
      if (ids.length) {
        setDeleted((previous) => [...previous, ...ids]);
        setQuote((current) => current && ids.includes(current.id) ? undefined : current);
      }
      const oldest = olderRef.current[0]?.seq, latest = olderRef.current.at(-1)?.seq;
      if (oldest === undefined || latest === undefined) return;
      void (async () => {
        const fresh: GroupMessage[] = [];
        for (let next = latest + 1; next > oldest;) {
          const page = await groupApi<GroupHistory>("history", { groupId: id, before: next });
          if (closed) return;
          if (!page.messages.length) break;
          fresh.unshift(...page.messages);
          next = page.messages[0].seq;
          if (!page.hasMore) break;
        }
        setOlderPages((current) => [...current.filter((m) => m.seq < oldest), ...fresh.filter((m) => m.seq >= oldest)]);
      })().catch(() => {
        if (closed) return;
        setOlderPages([]);
        setOlderHasMore(null);
      });
    };
    window.addEventListener(PRIVACY_CHANGE, withdrawn);
    return () => { closed = true; window.removeEventListener(PRIVACY_CHANGE, withdrawn); };
  }, [id]);

  const last = data?.messages.at(-1)?.seq;
  useEffect(() => {
    const read = () => {
      if (last && !before && !document.hidden) void groupApi("read", { groupId: id, seq: last }).catch(() => {});
    };
    read();
    document.addEventListener("visibilitychange", read);
    return () => document.removeEventListener("visibilitychange", read);
  }, [id, last, before]);
  useEffect(() => {
    setLive(!!data?.deliveries.some((d) => WORKING.includes(d.status)));
    if (!data) return;
    const held = new Set(data.messages.map((m) => m.id));
    setOutgoing((current) => current.some((o) => o.sentId && held.has(o.sentId)) ? current.filter((o) => !o.sentId || !held.has(o.sentId)) : current);
  }, [data]);

  const messages = useMemo(() => {
    if (!data) return [];
    const hidden = new Set(deleted);
    const list: GroupMessage[] = [];
    for (const m of [...olderPages, ...data.messages]) {
      if (hidden.has(m.id)) continue;
      hidden.add(m.id);
      list.push(m);
    }
    for (const o of outgoing) if (!o.sentId || !hidden.has(o.sentId)) list.push(o.message);
    return list;
  }, [data, olderPages, deleted, outgoing]);
  const open = useMemo(() => data?.deliveries.filter((d) => OPEN.includes(d.status)) ?? [], [data]);
  useLayoutEffect(() => { scroll.applyLayout(); }, [messages.length, last, open.length, scroll.applyLayout]);
  useLayoutEffect(() => { if (sendPin) scroll.pinToBottom("auto"); }, [sendPin, scroll.pinToBottom]);
  useEffect(() => {
    if (!jumpCollab || !data || data.group.id !== jumpCollab.groupId) return;
    const frame = window.requestAnimationFrame(() => {
      const card = document.getElementById(collaborationAnchor(jumpCollab.id));
      if (card) {
        scroll.detach();
        card.scrollIntoView({ block: "center", behavior: "smooth" });
      } else {
        store?.open(jumpCollab.id, jumpCollab.member);
      }
      onConsumedJumpCollab?.();
    });
    return () => window.cancelAnimationFrame(frame);
  }, [jumpCollab, data, scroll, store, onConsumedJumpCollab]);

  const control = useCallback(async (action: string, fields: Input) => {
    const digest = JSON.stringify([action, fields]);
    if (controlOp.current?.digest !== digest) controlOp.current = { digest, key: crypto.randomUUID() };
    setBusy(true);
    setError("");
    try {
      await groupApi(action, { ...fields, groupId: id, clientId: controlOp.current.key });
      controlOp.current = null;
    } catch (failure) {
      setError(userErrorText(failure, "操作失败"));
    } finally {
      setBusy(false);
      refreshGroups();
    }
  }, [id]);

  // Messages leave in the order they were written, and a retry repeats the same operation ID.
  const deliver = useCallback((item: Outgoing) => {
    sending.current = sending.current.then(async () => {
      try {
        const sent = await groupApi<{ id: string }>("send", { ...item.body, groupId: id, clientId: item.clientId });
        setOutgoing((list) => list.map((o) => o.clientId === item.clientId ? { ...o, sentId: sent.id, error: undefined } : o));
        refreshGroups();
      } catch (failure) {
        setOutgoing((list) => list.map((o) => o.clientId === item.clientId ? { ...o, error: userErrorText(failure, "发送失败") } : o));
      }
    });
  }, [id]);

  const members = useMemo(() => {
    const ids = data?.group.memberIds ?? [], lead = data?.group.leadId;
    return ids.map((member) => bots.find((bot) => bot.id === member)).filter((bot): bot is RecordRow => !!bot)
      .sort((a, b) => Number(b.id === lead) - Number(a.id === lead));
  }, [bots, data?.group.memberIds, data?.group.leadId]);

  if (!data) return <>
    <header>
      <div className="header-side"><button type="button" className="icon-button mobile-menu" aria-label="返回助手列表" onClick={menu}><ChevronLeft size={22} aria-hidden="true"/></button></div>
      <span/><div className="header-actions"/>
    </header>
    <div className="transcript">{loadError ? <p role="alert" className="group-empty">{loadError}<button type="button" className="text-button" onClick={refreshGroups}>重试</button></p>
      : <p role="status" className="group-empty is-loading">正在加载…</p>}</div>
  </>;

  const group = data.group;
  const botOf = (member: string | null) => bots.find((bot) => bot.id === member);
  const nameOf = (member: string) => str(botOf(member)?.name) || "已离群助手";
  const workAt = new Map(work.map((item) => [item.group!.messageId, item]));
  reply.current = (item) => {
    const from = messages.find((m) => m.id === item.group?.messageId);
    if (from) setQuote({ ...from, content: (item.endedAt === null && item.question) || item.title });
    composer.current?.focus();
  };
  const decideWork = async (allow: boolean) => {
    setConsent(allow);
    await control("dispatch-consent", { allow });
    setConsent(undefined);
  };
  const consenting = data.dispatchConsent;
  const failedCopy = new Map(outgoing.map((o) => [o.message.id, o]));

  const send = (text: string, mentions: string[], files: GroupFile[]) => {
    const clientId = crypto.randomUUID();
    const item: Outgoing = {
      clientId,
      body: { content: text, mentions, quoteId: quote?.id, fileIds: files.map((file) => file.id) },
      message: {
        id: `optimistic:${clientId}`, rootId: `optimistic:${clientId}`, seq: Number.MAX_SAFE_INTEGER, senderId: null, author: initial || "我",
        content: text, mentions, quoteId: quote?.id ?? null, files, route: "sending", note: "", createdAt: Date.now(),
      },
    };
    setOutgoing((list) => [...list, item]);
    setQuote(undefined);
    newest();
    setSendPin((n) => n + 1);
    deliver(item);
  };
  const retry = (item: Outgoing) => {
    setOutgoing((list) => list.map((o) => o.clientId === item.clientId ? { ...o, error: undefined } : o));
    deliver(item);
  };
  const loadOlder = async () => {
    const earliest = messages[0]?.seq;
    if (loadingOlder || !earliest) return;
    setLoadingOlder(true);
    setError("");
    try {
      const page = await groupApi<GroupHistory>("history", { groupId: id, before: earliest });
      scroll.capturePrependAnchor();
      setOlderPages((previous) => {
        const known = new Set(previous.map((m) => m.id));
        return [...page.messages.filter((m) => !known.has(m.id)), ...previous];
      });
      setOlderHasMore(page.hasMore);
    } catch (failure) {
      setError(userErrorText(failure, "加载失败"));
    } finally {
      setLoadingOlder(false);
    }
  };
  const jump = async (messageId: string) => {
    const element = document.getElementById(`group-message-${messageId}`);
    if (element) {
      scroll.detach();
      element.scrollIntoView({ block: "center" });
      return;
    }
    try {
      const page = await groupApi<GroupHistory>("history", { groupId: id, through: messageId, limit: 1 });
      if (!page.messages.length) return;
      setOlderPages([]);
      setOlderHasMore(null);
      setBefore(page.messages[0].seq + 1);
    } catch (failure) {
      setError(userErrorText(failure, "找不到引用的消息"));
    }
  };
  const copy = async (m: GroupMessage) => {
    try {
      await navigator.clipboard.writeText(m.content);
      setCopied(m.id);
      setTimeout(() => setCopied((current) => current === m.id ? "" : current), 1500);
    } catch { setError("复制失败"); }
  };
  const stopAll = () => {
    const roots = new Map(open.map((d) => [d.rootId, d.messageId]));
    void (async () => { for (const messageId of roots.values()) await control("stop", { messageId }); })();
  };
  const row = (m: GroupMessage, index: number) => {
    const previous = messages[index - 1], next = messages[index + 1];
    const mine = !m.senderId, sent = !m.id.startsWith("optimistic:");
    const joined = joins(previous, m), ends = !next || !joins(m, next);
    const day = dayOf(m.createdAt), bot = botOf(m.senderId);
    const pending = failedCopy.get(m.id), actions = sent && actionMessage === m.id;
    // Core quotes the message being answered. Repeating it is only useful when something came in between.
    const quoted = m.quoteId && m.quoteId !== previous?.id ? messages.find((x) => x.id === m.quoteId) : undefined;
    const showQuote = !!m.quoteId && m.quoteId !== previous?.id;
    const unwritten = m.mentions.filter((member) => !m.content.includes(`@${nameOf(member)}`));
    const failures = data.deliveries.filter((d) => d.messageId === m.id && d.status === "failed");
    const item = workAt.get(m.id);
    return <div key={m.id} id={`group-message-${m.id}`}>
      {day && day !== dayOf(previous?.createdAt ?? 0) ? <div className="day-divider"><span>{day}</span></div> : null}
      <SelectableMessage id={m.id} disabled={!sent} selection={selection} toggle={(key) => setSelection((current) => {
        const nextSet = new Set(current);
        if (!nextSet.delete(key)) nextSet.add(key);
        return nextSet;
      })}>
        <article className={`message ${mine ? "user" : "assistant"} ${joined ? "joined" : ""} ${ends ? "group-end" : ""}`} data-message-id={m.id}>
          {mine ? null : ends ? <button type="button" className="message-avatar-button" aria-label={`@${m.author}`} title={`@${m.author}`} disabled={!bot || group.archived} onClick={() => { if (bot) mention.current(bot); }}><AgentAvatar bot={bot} allBots={bots} size={26}/></button> : <span className="message-gutter" aria-hidden="true"/>}
          <div className="message-body" {...(sent && !item && messageActionTarget(m.id, actions, toggleActions))}>
            {!mine && !joined ? <div className="group-sender"><strong>{m.author}</strong>{m.senderId === group.leadId ? <span className="group-lead">负责</span> : null}</div> : null}
            {showQuote ? <button type="button" className="group-quote" onClick={() => void jump(m.quoteId!)}><CornerUpLeft size={11} aria-hidden="true"/><span>{quoted ? `${quoted.senderId ? quoted.author : "我"}：${quoted.content.replace(/\s+/g, " ").slice(0, 80)}` : "查看引用"}</span></button> : null}
            {item ? <BotCollaborationCard item={item}/> : <div className="bubble">
              {unwritten.length ? <div className="group-mentions">{unwritten.map((member) => <span key={member}>@{nameOf(member)}</span>)}</div> : null}
              {m.content ? <RichText value={m.content}/> : null}
              {m.files.length ? <div className="message-files">{m.files.map((file) => <GroupAttachment key={file.id} groupId={id} file={file} disabled={!sent} onError={setError}/>)}</div> : null}
            </div>}
            {pending?.error ? <div className="group-line is-error" role="alert"><span>{pending.error}</span><button type="button" onClick={() => retry(pending)}>重试</button><button type="button" onClick={() => setOutgoing((list) => list.filter((o) => o !== pending))}>删除</button></div> : null}
            {failures.map((d) => <div className="group-line is-error" key={d.id}><span>{nameOf(d.botId)}{d.detail ? `：${d.detail}` : " 没有回复"}</span>{group.archived ? null : <button type="button" disabled={busy} onClick={() => void control("retry", { messageId: m.id, deliveryId: d.id })}>重试</button>}</div>)}
            {m.note ? <div className="group-line">{m.note}</div> : null}
            {ends || actions ? <div className="message-meta">
              {m.createdAt ? <time>{clock(m.createdAt)}</time> : null}
              {actions ? <span className="message-tools">
                {group.archived ? null : <button type="button" className="tool-link" onClick={() => { setQuote(m); toggleActions(m.id); }}><CornerUpLeft size={11}/>引用</button>}
                <button type="button" className="tool-link" onClick={() => void copy(m)}>{copied === m.id ? <><Check size={11}/>已复制</> : <><Copy size={11}/>复制</>}</button>
              </span> : null}
            </div> : null}
          </div>
        </article>
      </SelectableMessage>
    </div>;
  };
  const working = (d: GroupDelivery) => {
    const bot = botOf(d.botId), external = !!bot?.external_platform;
    const label = stuckLabels[d.status] ?? (external ? "等待回复" : d.status === "queued" ? "排队中" : "正在回复");
    return <article className="message assistant group-end group-working" key={d.id}>
      <AgentAvatar bot={bot} allBots={bots} size={26} animate={WORKING.includes(d.status)}/>
      <div className="group-working-row" role="status">
        <strong>{nameOf(d.botId)}</strong><span>{label}{WORKING.includes(d.status) ? <Waiting since={messages.find((m) => m.id === d.messageId)?.createdAt ?? 0}/> : null}</span>
        {WORKING.includes(d.status) ? <span className="processing-dots" aria-hidden="true"><span/><span/><span/></span> : null}
        {d.status === "paused" ? <button type="button" disabled={busy} onClick={() => void control("resume", { messageId: d.messageId, deliveryId: d.id })}>继续</button> : null}
        {d.stage === "summary" && d.status === "waiting" ? <button type="button" disabled={busy} onClick={() => void control("summarize", { messageId: d.messageId })}>汇总已有回复</button> : null}
        <button type="button" disabled={busy} aria-label={`停止 ${nameOf(d.botId)}`} onClick={() => void control("stop", { messageId: d.messageId, deliveryId: d.id })}>停止</button>
      </div>
    </article>;
  };
  const atLatest = before === undefined;
  const unseen = awayFrom === undefined ? 0 : messages.filter((m) => m.senderId && m.seq > awayFrom && m.seq !== Number.MAX_SAFE_INTEGER).length;
  return <>
    <header>
      <div className="header-side"><button type="button" className="icon-button mobile-menu" aria-label="返回助手列表" onClick={menu}><ChevronLeft size={22} aria-hidden="true"/></button></div>
      <button type="button" className="contact-heading who group-heading" aria-label={`${group.name}，群资料`} onClick={() => edit(group)}>
        <GroupAvatar group={group} bots={bots} initial={initial} size={28}/><strong>{group.name}</strong>
      </button>
      <div className="header-actions">
        <button type="button" className="group-members" aria-label={`${members.length} 位成员`} onClick={() => edit(group)}>
          {members.slice(0, 5).map((bot) => <AgentAvatar key={str(bot.id)} bot={bot} allBots={bots} size={22}/>)}
          {members.length > 5 ? <span className="group-members-more">+{members.length - 5}</span> : null}
        </button>
        <button type="button" className="icon-button" aria-label="群资料" onClick={() => edit(group)}><MoreHorizontal size={18}/></button>
      </div>
    </header>
    {error ? <div role="alert" className="error-banner">{error}<button type="button" aria-label="关闭错误" onClick={() => setError("")}><X size={16}/></button></div>
      : loadError ? <div role="alert" className="error-banner">{loadError}<button type="button" onClick={refreshGroups}>重试</button></div> : null}
    <div className="transcript" ref={scrollRef} onScroll={(event) => {
      scroll.onScroll();
      const el = event.currentTarget;
      const away = el.scrollHeight - el.scrollTop - el.clientHeight > 160;
      setAwayFrom((current) => away ? current ?? last ?? 0 : undefined);
    }}>
      <div className="transcript-inner" ref={contentRef}>
        {olderHasMore ?? data.hasMore ? <button type="button" className="older" disabled={loadingOlder} onClick={() => void loadOlder()}>{loadingOlder ? "正在加载…" : "更早的消息"}</button> : null}
        {!messages.length && !open.length ? <div className="group-start">
          <div>{members.map((bot) => <button type="button" key={str(bot.id)} disabled={group.archived} onClick={() => mention.current(bot)}>
            <AgentAvatar bot={bot} allBots={bots} size={52}/><strong>{bot.name}</strong>{bot.id === group.leadId ? <span className="group-lead">负责</span> : null}
          </button>)}</div>
          {members.length ? null : <button type="button" className="group-add" onClick={() => edit(group)}>添加成员</button>}
        </div> : null}
        {messages.map(row)}
        {atLatest ? open.map(working) : null}
      </div>
    </div>
    <div className="composer-dock">
      {awayFrom !== undefined || !atLatest ? <button type="button" className={`scroll-pill ${unseen ? "has-new" : ""}`} onClick={() => { newest(); scroll.pinToBottom(atLatest ? "smooth" : "auto"); }}><ArrowDown size={15} strokeWidth={2.2} aria-hidden="true"/><span>{!atLatest ? "返回最新消息" : unseen ? `${unseen} 条新消息` : "回到底部"}</span></button> : null}
      {selection ? <MessageSelectionBar groupId={id} ids={messages.filter((m) => selection.has(m.id)).map((m) => m.id)}
        close={() => setSelection(null)} updated={refreshGroups} deleted={(ids) => {
          setDeleted((previous) => [...previous, ...ids]);
          if (quote && ids.includes(quote.id)) setQuote(undefined);
        }}/>
        : group.archived ? <p className="group-archived">群已归档</p>
        : <>
          {consenting ? <div className="collab-ask group-consent" role="group" aria-label="允许在这个群派活">
            <strong>允许在这个群干活？</strong>
            <p>{consenting.externalIds.map(nameOf).join("、")} 能看到群里的消息</p>
            <div>
              <button type="button" data-primary disabled={consent !== undefined} onClick={() => void decideWork(true)}>允许</button>
              <button type="button" disabled={consent !== undefined} onClick={() => void decideWork(false)}>不允许</button>
            </div>
          </div> : null}
          <CollaborationDock items={openCollaborations(work)} revision={messages.length} onOpen={(entry) => {
            const card = document.getElementById(collaborationAnchor(entry.id));
            if (!card) { store?.open(entry.id, activeMemberName(entry)); return; }
            scroll.detach();
            card.scrollIntoView({ block: "center", behavior: "smooth" });
          }}/>
          <GroupComposer key={id} composer={composer} groupId={id} name={group.name} members={members} bots={bots} leadId={group.leadId} mention={mention}
            quote={quote} clearQuote={() => setQuote(undefined)} onError={setError} onSend={send}
            onStop={open.length ? stopAll : undefined} stopping={busy}/></>}
    </div>
  </>;
}

function GroupComposer({ composer, groupId, name, members, bots, leadId, mention, quote, clearQuote, onSend, onStop, stopping, onError }: {
  composer: RefObject<HTMLTextAreaElement | null>;
  groupId: string; name: string; members: RecordRow[]; bots: RecordRow[]; leadId: string | null;
  /** Set here so an avatar in the conversation can put its name into the field. */
  mention: RefObject<(bot: RecordRow) => void>;
  quote?: GroupMessage; clearQuote(): void; onError(message: string): void;
  onSend(text: string, mentions: string[], files: GroupFile[]): void; onStop?: () => void; stopping: boolean;
}) {
  const field = composer, fileInput = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState("");
  const [caret, setCaret] = useState(0);
  const [picked, setPicked] = useState<string[]>([]);
  const [choice, setChoice] = useState(0);
  const [dismissed, setDismissed] = useState("");
  const [files, setFiles] = useState<GroupFile[]>([]);
  const [uploading, setUploading] = useState(0);
  const [dictating, setDictating] = useState(false);
  const imeEndedAt = useRef(0);
  const caretAfter = useRef<number | undefined>(undefined);
  useComposerAutosize(field, draft, groupId, "parent");
  const roster = useMemo(() => members.map((bot) => ({ id: str(bot.id), name: str(bot.name) })), [members]);
  const query = mentionQuery(draft, caret, roster);
  const queryKey = query ? `${query.start}:${query.text}` : "";
  const matches = query && dismissed !== queryKey ? members.filter((bot) => str(bot.name).toLocaleLowerCase().includes(query.text.toLocaleLowerCase())) : [];
  const selected = Math.min(choice, Math.max(0, matches.length - 1));
  useEffect(() => { setChoice(0); }, [queryKey]);
  useLayoutEffect(() => {
    if (caretAfter.current === undefined) return;
    field.current?.setSelectionRange(caretAfter.current, caretAfter.current);
    caretAfter.current = undefined;
  }, [draft]);
  useEffect(() => { if (quote) field.current?.focus({ preventScroll: true }); }, [quote]);

  const place = (text: string, at: number) => {
    caretAfter.current = at;
    setDraft(text);
    setCaret(at);
    field.current?.focus({ preventScroll: true });
  };
  const pick = (bot: RecordRow) => {
    if (!query) return;
    const next = applyMention(draft, caret, query.start, str(bot.name));
    setPicked((ids) => [...ids, str(bot.id)]);
    setDismissed(`${query.start}:${str(bot.name)} `);
    place(next.text, next.caret);
  };
  const startMention = () => {
    const at = field.current?.selectionStart ?? draft.length;
    const lead = at > 0 && /[A-Za-z0-9_.+-]/.test(draft[at - 1]) ? " @" : "@";
    setDismissed("");
    place(draft.slice(0, at) + lead + draft.slice(at), at + lead.length);
  };
  mention.current = (bot) => {
    const at = field.current?.selectionStart ?? draft.length;
    const next = applyMention(`${draft.slice(0, at)}@${draft.slice(at)}`, at + 1, at, str(bot.name));
    setPicked((ids) => [...ids, str(bot.id)]);
    setDismissed(`${at}:${str(bot.name)} `);
    place(next.text, next.caret);
  };
  // Who will answer, by the same rule Core uses: the names written, else the quoted Bot, else the lead.
  const written = mentionedMembers(draft, roster, picked);
  const answering = (written.length ? written : [members.some((bot) => bot.id === quote?.senderId) ? quote!.senderId! : leadId ?? ""])
    .map((id) => members.find((bot) => bot.id === id)).filter((bot): bot is RecordRow => !!bot);
  const ready = (!!draft.trim() || files.length > 0) && !uploading && !dictating;
  const submit = (event?: FormEvent) => {
    event?.preventDefault();
    if (!ready) return;
    const text = draft.trim();
    onSend(text, mentionedMembers(text, roster, picked), files);
    setDraft("");
    setCaret(0);
    setPicked([]);
    setFiles([]);
  };
  const upload = async (list: FileList | null) => {
    const chosen = Array.from(list ?? []);
    if (!chosen.length) return;
    if (files.length + chosen.length > MAX_FILES) { onError(`每条消息最多 ${MAX_FILES} 个文件`); return; }
    const large = chosen.find((file) => file.size > MAX_FILE_BYTES);
    if (large) { onError(`${large.name} 超过 25 MB`); return; }
    setUploading((n) => n + chosen.length);
    for (const file of chosen) {
      try {
        const saved = await groupApi<GroupFile>("upload", { groupId, name: file.name, data: await dataOf(file) });
        setFiles((current) => [...current, saved]);
      } catch (failure) {
        onError(userErrorText(failure, `${file.name} 上传失败`));
      } finally {
        setUploading((n) => n - 1);
      }
    }
  };
  return <div className="composer-area">
    {quote ? <div className="quote-bar"><div><strong>引用 {quote.senderId ? quote.author : "我"}</strong><span>{quote.content.replace(/\s+/g, " ").slice(0, 140)}</span></div><button type="button" aria-label="取消引用" onClick={clearQuote}><X size={14}/></button></div> : null}
    {matches.length ? <div className="at-menu" role="listbox" aria-label="群成员">{matches.map((bot, index) => <button type="button" role="option" aria-selected={index === selected} key={str(bot.id)} className={index === selected ? "selected" : ""} onMouseDown={(event) => { event.preventDefault(); pick(bot); }}>
      <AgentAvatar bot={bot} allBots={bots} size={28}/>
      <div><strong>{bot.name}{bot.id === leadId ? <span className="group-lead">负责</span> : null}</strong><span>{str(bot.instructions).split("\n")[0] || (bot.external_platform ? "外部 Bot" : "")}</span></div>
    </button>)}</div> : null}
    <input ref={fileInput} type="file" hidden multiple aria-label="添加群文件" onChange={(event) => { void upload(event.target.files); event.target.value = ""; }}/>
    <form className="composer conversation-input message-composer glass" onSubmit={submit}
      onDragOver={(event) => { if (event.dataTransfer.types.includes("Files")) event.preventDefault(); }}
      onDrop={(event) => { if (!event.dataTransfer.files.length) return; event.preventDefault(); void upload(event.dataTransfer.files); }}>
      {files.length || uploading ? <div className="attachment-drafts" role="list" aria-label="待发送附件">
        {files.map((file) => <div className="attachment-file-draft" role="listitem" key={file.id}>
          <span className="attachment-file-draft-icon" aria-hidden="true"><FileText size={15}/></span><span title={file.name}>{file.name}</span>
          <button type="button" className="attachment-file-remove" aria-label={`移除 ${file.name}`} onClick={() => setFiles((current) => current.filter((x) => x.id !== file.id))}><X size={12}/></button>
        </div>)}
        {uploading ? <div className="attachment-file-draft" role="listitem" aria-busy="true"><span>正在上传 {uploading} 个文件</span></div> : null}
      </div> : null}
      <textarea ref={field} rows={1} value={draft} aria-label="群消息" placeholder={`给 ${name} 发消息…`}
        onChange={(event) => { setDraft(event.target.value); setCaret(event.target.selectionStart); setDismissed(""); }}
        onSelect={(event) => setCaret(event.currentTarget.selectionStart)}
        onPaste={(event) => { if (!event.clipboardData.files.length) return; event.preventDefault(); void upload(event.clipboardData.files); }}
        onCompositionEnd={() => { imeEndedAt.current = Date.now(); }}
        onKeyDown={(event) => {
          // The Enter that commits an input-method candidate must neither pick a member nor send.
          if (event.nativeEvent.isComposing || Date.now() - imeEndedAt.current < 150) return;
          if (matches.length) {
            if (event.key === "ArrowDown" || event.key === "ArrowUp") {
              event.preventDefault();
              setChoice((selected + (event.key === "ArrowDown" ? 1 : matches.length - 1)) % matches.length);
              return;
            }
            if (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey)) { event.preventDefault(); pick(matches[selected]); return; }
            if (event.key === "Escape") { event.preventDefault(); setDismissed(queryKey); return; }
          }
          if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); submit(); }
        }}/>
      <div className="composer-toolbar">
        <div className="composer-actions">
          <button type="button" className="composer-add" aria-label="添加附件" disabled={files.length >= MAX_FILES} onClick={() => fileInput.current?.click()}><Plus size={20} aria-hidden="true"/></button>
          {members.length ? <button type="button" className="composer-add" aria-label="提及成员" onMouseDown={(event) => event.preventDefault()} onClick={startMention}><AtSign size={18} aria-hidden="true"/></button> : null}
        </div>
        <span className="group-answering" aria-live="polite">{answering.length ? <>
          {answering.slice(0, 3).map((bot) => <AgentAvatar key={str(bot.id)} bot={bot} allBots={bots} size={18}/>)}
          <span>{answering.length > 2 ? `${answering.length} 位成员` : answering.map((bot) => str(bot.name)).join("、")}来回复</span>
        </> : null}</span>
        <DictationButton field={field} change={setDraft} error={onError} activeChange={setDictating} send={submit} canSend={!uploading}/>
        {onStop && !draft.trim() && !files.length
          ? <button type="button" className="send stop" aria-label="停止回复" title="停止回复" disabled={stopping} onClick={onStop}><Square size={12} fill="currentColor" strokeWidth={0}/></button>
          : <button className="send" aria-label="发送消息" disabled={!ready} onMouseDown={(event) => event.preventDefault()}><ArrowUp size={19}/></button>}
      </div>
    </form>
  </div>;
}
