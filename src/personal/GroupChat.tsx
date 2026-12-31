// One group's conversation. It uses the private chat's transcript and composer styles; only the member strip,
// the names above replies and the inline @ menu are its own.
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type KeyboardEvent, type RefObject } from "react";
import { ArrowDown, ArrowUp, AtSign, Check, ChevronDown, ChevronLeft, ClipboardList, Copy, CornerUpLeft, FileText, MoreHorizontal, Plus, Square, X } from "lucide-react";
import type { BotCollaboration } from "../../shared/bot-collaboration";
import type { GroupDelivery, GroupDiscuss, GroupFile, GroupHistory, GroupMessage } from "../../shared/personal-groups";
import { useTranscriptScroll } from "../lib/bottom-follow";
import { userErrorText } from "../lib/http-errors";
import { RichText } from "./AgentDesktop";
import { str, type RecordRow } from "./api";
import { useComposerAutosize } from "./cli-agents/composer-autosize";
import { activeMemberName, openCollaborations, useCollaborations } from "./bot-collaborations";
import { AgentAvatar } from "./components/AgentAvatar";
import { useAnchoredPopover } from "./components/anchored-popover";
import { BotCollaborationCard, collaborationAnchor, CollaborationDock } from "./components/BotCollaborationCard";
import { ImageLightbox } from "./components/ImageLightbox";
import { messageActionTarget, MessageSelectionBar, SelectableMessage, useMessageActions } from "./components/MessageSelection";
import { DictationButton } from "./dictation/DictationButton";
import {
  cleanGroupPreview,
  handoffContent,
  resolveAnswerers,
  RESPOND_MESSAGE,
  SUMMARY_PICK_LIMIT,
  summaryActionState,
  thinkingState,
  type AnswerPlan,
  type SummaryActionsPlan,
  type WhoTarget,
} from "./group-discuss";
import { groupApi, GroupAvatar, refreshGroups, useGroupData, type Input } from "./GroupContacts";
import { formatWorkTitle, type GroupBoardWork } from "./group-board";
import { boardText } from "./group-board-i18n";
import { applyMention, mentionedMembers, mentionQuery } from "./group-mentions";
import { approvalButton } from "./ui/overlay";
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
  if (previous.part || message.part || previous.discuss || message.discuss) return false;
  const gap = message.createdAt - previous.createdAt;
  return gap >= 0 && gap <= JOIN_MS && dayOf(previous.createdAt) === dayOf(message.createdAt);
}

function moveMenuFocus(container: HTMLElement | null, direction: 1 | -1 | "first" | "last") {
  if (!container) return;
  const items = Array.from(container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"], [role="menuitem"]'));
  if (!items.length) return;
  if (direction === "first") { items[0].focus(); return; }
  if (direction === "last") { items[items.length - 1].focus(); return; }
  const current = items.indexOf(document.activeElement as HTMLButtonElement);
  const next = current < 0 ? (direction === 1 ? 0 : items.length - 1) : (current + direction + items.length) % items.length;
  items[next].focus();
}

function handleMenuKeyDown(event: KeyboardEvent<HTMLDivElement>, close: () => void) {
  if (event.key === "ArrowDown") { event.preventDefault(); moveMenuFocus(event.currentTarget, 1); }
  else if (event.key === "ArrowUp") { event.preventDefault(); moveMenuFocus(event.currentTarget, -1); }
  else if (event.key === "Home") { event.preventDefault(); moveMenuFocus(event.currentTarget, "first"); }
  else if (event.key === "End") { event.preventDefault(); moveMenuFocus(event.currentTarget, "last"); }
  else if (event.key === "Tab") { close(); }
}

export function GroupChat({ id, focus, jumpCollab, onConsumedJumpCollab, bots, initial, menu, edit, work, reply, boardOpen = false, onToggleBoard, jumpMessage, continueWork, onGroupState }: {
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
  boardOpen?: boolean;
  onToggleBoard?(opener?: HTMLElement | null): void;
  jumpMessage?: RefObject<(messageId: string) => void>;
  continueWork?: RefObject<(item: GroupBoardWork) => void>;
  onGroupState?(info: { id: string; name: string; archived: boolean; revision: string; active: boolean }): void;
}) {
  const [before, setBefore] = useState<number | undefined>(focus ? focus + 1 : undefined);
  const [olderPages, setOlderPages] = useState<GroupMessage[]>([]);
  const [olderHasMore, setOlderHasMore] = useState<boolean | null>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [outgoing, setOutgoing] = useState<Outgoing[]>([]);
  const [selection, setSelection] = useState<Set<string> | null>(null);
  const [deleted, setDeleted] = useState<string[]>([]);
  const [quote, setQuote] = useState<GroupMessage>();
  const [workChoice, setWorkChoice] = useState<{ work: GroupBoardWork; clientId?: string }>();
  const [copied, setCopied] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const store = useCollaborations();
  const [live, setLive] = useState(false);
  const [sendPin, setSendPin] = useState(0);
  const [thinkingExpanded, setThinkingExpanded] = useState(false);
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
      setWorkChoice(undefined);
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
    if (data?.group.archived) setWorkChoice(undefined);
    if (!data) return;
    const held = new Set(data.messages.map((m) => m.id));
    setOutgoing((current) => current.some((o) => o.sentId && held.has(o.sentId)) ? current.filter((o) => !o.sentId || !held.has(o.sentId)) : current);
  }, [data]);

  const boardStateRevision = useMemo(() => {
    if (!data) return "";
    const deliveries = data.deliveries.map((d) => `${d.id}:${d.status}`).join(",");
    return `${data.group.version}:${data.group.archived ? 1 : 0}:${data.messages.length}:${last ?? 0}:${deliveries}`;
  }, [data, last]);
  useEffect(() => {
    if (!data || !onGroupState) return;
    onGroupState({
      id: data.group.id,
      name: data.group.name,
      archived: data.group.archived,
      revision: boardStateRevision,
      active: live,
    });
  }, [data, boardStateRevision, live, onGroupState]);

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
  const thinking = useMemo(() => thinkingState(open), [open]);
  useEffect(() => { if (!open.length) setThinkingExpanded(false); }, [open.length]);
  useLayoutEffect(() => { scroll.applyLayout(); }, [messages.length, last, open.length, thinkingExpanded, scroll.applyLayout]);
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
        const sent = await groupApi<{ id: string; workId?: string }>("send", { ...item.body, groupId: id, clientId: item.clientId });
        setWorkChoice((current) => current?.clientId === item.clientId ? undefined : current);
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

  if (continueWork) continueWork.current = (item) => {
    if (group.archived || !item.status) return;
    setSelection(null);
    setWorkChoice({ work: item });
    composer.current?.focus({ preventScroll: true });
  };
  // Reserve the choice for one queued message. A failure makes it available
  // again, and a late acknowledgement cannot clear a newer selection.
  const nextWork = workChoice && !outgoing.some((o) => o.clientId === workChoice.clientId && !o.error)
    ? workChoice.work : undefined;
  const send = (text: string, mentions: string[], files: GroupFile[], discuss?: GroupDiscuss) => {
    const clientId = crypto.randomUUID();
    const chosen = discuss ? undefined : nextWork;
    if (chosen) setWorkChoice({ work: chosen, clientId });
    const item: Outgoing = {
      clientId,
      body: {
        content: text, mentions, quoteId: quote?.id, fileIds: files.map((file) => file.id),
        ...(discuss ? { discuss } : {}), ...(chosen ? { workId: chosen.id } : {}),
      },
      message: {
        id: `optimistic:${clientId}`, rootId: `optimistic:${clientId}`, seq: Number.MAX_SAFE_INTEGER, senderId: null, author: initial || "我",
        content: text, mentions, quoteId: quote?.id ?? null, files, route: discuss ? "discuss" : "sending",
        note: chosen ? formatWorkTitle(chosen) : "", createdAt: Date.now(),
        ...(discuss ? { discuss } : {}),
      },
    };
    setOutgoing((list) => [...list, item]);
    setQuote(undefined);
    newest();
    setSendPin((n) => n + 1);
    deliver(item);
  };
  const sendSummaryAction = async (body: Input) => {
    // Refresh on refusal too: another device may have moved this round on.
    try { await groupApi<{ id: string }>("send", { ...body, groupId: id }); }
    catch (failure) { refreshGroups(); throw failure; }
    newest();
    setSendPin((n) => n + 1);
    refreshGroups();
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
  if (jumpMessage) {
    jumpMessage.current = (messageId: string) => {
      void jump(messageId);
    };
  }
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
  const atLatest = before === undefined;
  const summaryActions = summaryActionState({
    messages,
    deliveries: data.deliveries,
    open,
    memberIds: members.map((bot) => str(bot.id)),
    leadId: group.leadId,
    archived: group.archived,
    atLatest,
    canDiscuss: data.canDiscuss,
  });
  const row = (m: GroupMessage, index: number) => {
    const previous = messages[index - 1], next = messages[index + 1];
    const mine = !m.senderId, sent = !m.id.startsWith("optimistic:");
    const joined = joins(previous, m), ends = !next || !joins(m, next);
    const day = dayOf(m.createdAt), bot = botOf(m.senderId);
    const pending = failedCopy.get(m.id), actions = sent && actionMessage === m.id;
    const failures = data.deliveries.filter((d) => d.messageId === m.id && d.status === "failed");
    if (mine && m.discuss === "respond") {
      return <div key={m.id} id={`group-message-${m.id}`}>
        {day && day !== dayOf(previous?.createdAt ?? 0) ? <div className="day-divider"><span>{day}</span></div> : null}
        <SelectableMessage id={m.id} disabled={!sent} selection={selection} toggle={(key) => setSelection((current) => {
          const nextSet = new Set(current);
          if (!nextSet.delete(key)) nextSet.add(key);
          return nextSet;
        })}>
          <div className="group-round-row" data-message-id={m.id} {...(sent && messageActionTarget(m.id, actions, toggleActions))}>
            <span className="group-round-line">互相回应</span>
            {pending?.error ? <div className="group-line is-error" role="alert"><span>{pending.error}</span><button type="button" onClick={() => retry(pending)}>重试</button><button type="button" onClick={() => setOutgoing((list) => list.filter((o) => o !== pending))}>删除</button></div> : null}
            {failures.map((d) => <div className="group-line is-error" key={d.id}><span>{nameOf(d.botId)}{d.detail ? `：${d.detail}` : " 没有回复"}</span>{group.archived ? null : <button type="button" disabled={busy} onClick={() => void control("retry", { messageId: m.id, deliveryId: d.id })}>重试</button>}</div>)}
            {actions ? <div className="message-meta">
              {m.createdAt ? <time>{clock(m.createdAt)}</time> : null}
              <span className="message-tools">
                <button type="button" className="tool-link" onClick={() => void copy(m)}>{copied === m.id ? <><Check size={11}/>已复制</> : <><Copy size={11}/>复制</>}</button>
              </span>
            </div> : null}
          </div>
        </SelectableMessage>
      </div>;
    }
    // Core quotes the message being answered. Repeating it is only useful when something came in between,
    // and discussion replies already sit inside their round.
    const quoted = m.quoteId && m.quoteId !== previous?.id ? messages.find((x) => x.id === m.quoteId) : undefined;
    const suppressDiscussQuote = !!m.part && (!quoted || quoted.rootId === m.rootId);
    const showQuote = !!m.quoteId && m.quoteId !== previous?.id && !suppressDiscussQuote;
    const unwritten = m.mentions.filter((member) => !m.content.includes(`@${nameOf(member)}`));
    const item = workAt.get(m.id);
    const showSummaryActions = summaryActions?.summaryId === m.id;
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
            {!mine && !joined ? <div className="group-sender">
              <strong>{m.author}</strong>
              {m.part === "summary" ? <span className="group-sender-note">收尾</span>
                : !m.part && m.senderId === group.leadId ? <span className="group-lead">负责</span> : null}
            </div> : null}
            {showQuote ? <button type="button" className="group-quote" onClick={() => void jump(m.quoteId!)}><CornerUpLeft size={11} aria-hidden="true"/><span>{quoted ? `${quoted.senderId ? quoted.author : "我"}：${cleanGroupPreview(quoted.content).slice(0, 80)}` : "查看引用"}</span></button> : null}
            {item ? <BotCollaborationCard item={item}/> : <div className="bubble">
              {unwritten.length ? <div className="group-mentions">{unwritten.map((member) => <span key={member}>@{nameOf(member)}</span>)}</div> : null}
              {m.content ? <RichText value={m.content}/> : null}
              {m.files.length ? <div className="message-files">{m.files.map((file) => <GroupAttachment key={file.id} groupId={id} file={file} disabled={!sent} onError={setError}/>)}</div> : null}
            </div>}
            {pending?.error ? <div className="group-line is-error" role="alert"><span>{pending.error}</span><button type="button" onClick={() => retry(pending)}>重试</button><button type="button" onClick={() => setOutgoing((list) => list.filter((o) => o !== pending))}>删除</button></div> : null}
            {failures.map((d) => <div className="group-line is-error" key={d.id}><span>{nameOf(d.botId)}{d.detail ? `：${d.detail}` : " 没有回复"}</span>{group.archived ? null : <button type="button" disabled={busy} onClick={() => void control("retry", { messageId: m.id, deliveryId: d.id })}>重试</button>}</div>)}
            {m.note ? <div className="group-line">{m.note}</div> : null}
            {(ends && !m.part) || actions ? <div className="message-meta">
              {m.createdAt ? <time>{clock(m.createdAt)}</time> : null}
              {actions ? <span className="message-tools">
                {group.archived ? null : <button type="button" className="tool-link" onClick={() => { setQuote(m); toggleActions(m.id); }}><CornerUpLeft size={11}/>引用</button>}
                <button type="button" className="tool-link" onClick={() => void copy(m)}>{copied === m.id ? <><Check size={11}/>已复制</> : <><Copy size={11}/>复制</>}</button>
              </span> : null}
            </div> : null}
            {showSummaryActions ? <SummaryActions key={m.id} summary={m} plan={summaryActions} bots={bots} botOf={botOf} nameOf={nameOf} onSendAction={sendSummaryAction}/> : null}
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
        {onToggleBoard ? (
          <button
            type="button"
            className={`icon-button group-board-toggle${boardOpen ? " is-active" : ""}`}
            aria-label={boardText(boardOpen ? "groupBoard.close" : "groupBoard.open")}
            title={boardText("groupBoard.title")}
            aria-expanded={boardOpen}
            aria-controls="group-board-panel"
            onClick={(event) => onToggleBoard(event.currentTarget)}
          >
            <ClipboardList size={18} aria-hidden="true"/>
          </button>
        ) : null}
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
        {atLatest && open.length ? (
          <div className="group-thinking-wrap">
            {thinking.collapsible ? <>
              <button type="button" className="group-thinking" aria-expanded={thinkingExpanded} onClick={() => setThinkingExpanded((value) => !value)}>
                <span className="group-avatar-pack" aria-hidden="true">
                  {thinking.botIds.slice(0, 5).map((botId) => <AgentAvatar key={botId} bot={botOf(botId)} allBots={bots} size={24} animate />)}
                </span>
                <span>{thinking.summarizing ? "在收尾" : "在想"}</span>
                <span className="processing-dots" aria-hidden="true"><span/><span/><span/></span>
              </button>
              {thinkingExpanded ? open.map(working) : null}
            </> : open.map(working)}
          </div>
        ) : null}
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
          <GroupComposer key={id} composer={composer} groupId={id} name={group.name} members={members} bots={bots} leadId={group.leadId} canDiscuss={data.canDiscuss === true && !nextWork} mention={mention}
            nextWork={nextWork} clearWork={() => setWorkChoice(undefined)}
            quote={quote} clearQuote={() => setQuote(undefined)} onError={setError} onSend={send}
            onStop={open.length ? stopAll : undefined} stopping={busy}/></>}
    </div>
  </>;
}

function SummaryActions({ summary, plan, bots, botOf, nameOf, onSendAction }: {
  summary: GroupMessage;
  plan: SummaryActionsPlan;
  bots: RecordRow[];
  botOf(id: string | null): RecordRow | undefined;
  nameOf(id: string): string;
  onSendAction(body: Input): Promise<void>;
}) {
  const [pending, setPending] = useState("");
  const [actionError, setActionError] = useState("");
  const [moreOpen, setMoreOpen] = useState(false);
  const lockRef = useRef(false);
  const opKeyRef = useRef<{ digest: string; key: string } | null>(null);
  const moreTriggerRef = useRef<HTMLButtonElement>(null);
  const moreMenuRef = useRef<HTMLDivElement>(null);
  const locked = !!pending;
  const visible = plan.handoffIds.slice(0, SUMMARY_PICK_LIMIT);
  const overflow = plan.handoffIds.slice(SUMMARY_PICK_LIMIT);

  useAnchoredPopover(moreOpen, moreMenuRef, () => moreTriggerRef.current, () => [moreTriggerRef.current], () => setMoreOpen(false), "content", "start");
  useEffect(() => {
    if (!moreOpen) return;
    const frame = window.requestAnimationFrame(() => { moveMenuFocus(moreMenuRef.current, "first"); });
    return () => window.cancelAnimationFrame(frame);
  }, [moreOpen]);

  const run = async (tag: string, body: Input) => {
    if (lockRef.current || locked) return;
    lockRef.current = true;
    setPending(tag);
    setActionError("");
    setMoreOpen(false);
    const digest = JSON.stringify(body);
    if (opKeyRef.current?.digest !== digest) opKeyRef.current = { digest, key: crypto.randomUUID() };
    try {
      await onSendAction({ ...body, clientId: opKeyRef.current.key });
      opKeyRef.current = null;
    } catch (failure) {
      lockRef.current = false;
      setPending("");
      setActionError(userErrorText(failure, "发送失败"));
    }
  };
  const handoff = (botId: string) => void run(`give:${botId}`, {
    content: handoffContent(nameOf(botId)),
    mentions: [botId],
    quoteId: summary.id,
    assign: true,
  });
  const respond = () => void run("respond", {
    content: RESPOND_MESSAGE,
    mentions: [],
    quoteId: summary.id,
    discuss: "respond",
  });

  return <div className="group-pick-wrap">
    <div className="group-pickrow" role="group" aria-label="后续操作">
      {visible.length ? <span className="group-pick-label">交给</span> : null}
      {visible.map((botId) => {
        const bot = botOf(botId);
        const tag = `give:${botId}`;
        return <button key={botId} type="button" className="group-pick" data-chosen={pending === tag ? "1" : undefined} {...approvalButton(locked)} onClick={() => handoff(botId)}>
          <AgentAvatar bot={bot} allBots={bots} size={22}/>
          <span>{nameOf(botId)}</span>
        </button>;
      })}
      {overflow.length ? <>
        <button ref={moreTriggerRef} type="button" className="group-pick is-plain" aria-haspopup="menu" aria-expanded={moreOpen} {...approvalButton(locked)} onClick={() => setMoreOpen((open) => !open)}>更多</button>
        {moreOpen ? <div ref={moreMenuRef} popover="manual" className="composer-popover group-pick-more" role="menu" aria-label="更多成员" onKeyDown={(event) => handleMenuKeyDown(event, () => setMoreOpen(false))}>
          {overflow.map((botId) => <button key={botId} type="button" role="menuitem" {...approvalButton(locked)} onClick={() => handoff(botId)}>
            <AgentAvatar bot={botOf(botId)} allBots={bots} size={24}/>
            <span className="group-whom-label">{nameOf(botId)}</span>
          </button>)}
        </div> : null}
      </> : null}
      {plan.canRespond ? <button type="button" className="group-pick is-plain" data-chosen={pending === "respond" ? "1" : undefined} {...approvalButton(locked)} onClick={respond}>再碰一轮</button> : null}
    </div>
    {actionError ? <p className="group-pick-error" role="alert">{actionError}</p> : null}
  </div>;
}

function WhoMenu({ members, bots, leadId, canDiscuss, answer, onSelect, focusField }: {
  members: RecordRow[];
  bots: RecordRow[];
  leadId: string | null;
  canDiscuss: boolean;
  answer: AnswerPlan;
  onSelect(target: WhoTarget): void;
  focusField(): void;
}) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const lead = members.find((bot) => str(bot.id) === leadId);
  const allowDiscuss = canDiscuss && members.length >= 2 && !!lead;
  const answerBots = answer.displayIds.map((id) => members.find((bot) => str(bot.id) === id)).filter((bot): bot is RecordRow => !!bot);

  useAnchoredPopover(open, menuRef, () => triggerRef.current, () => [triggerRef.current], () => setOpen(false), 290, "end");
  useEffect(() => {
    if (!open) return;
    const frame = window.requestAnimationFrame(() => {
      const checked = menuRef.current?.querySelector<HTMLButtonElement>('[aria-checked="true"]');
      if (checked) checked.focus();
      else moveMenuFocus(menuRef.current, "first");
    });
    return () => window.cancelAnimationFrame(frame);
  }, [open, allowDiscuss]);

  if (!members.length) return <span className="group-whom-spacer"/>;

  const choose = (next: WhoTarget) => {
    onSelect(next);
    setOpen(false);
    focusField();
  };
  const label = answer.mode === "all"
    ? "大家都说说"
    : answerBots.length > 2
      ? `${answerBots.length} 位成员来答`
      : answerBots.length
        ? `${answerBots.map((bot) => str(bot.name)).join("、")}来答`
        : "谁来答";

  return <div className="group-whom-wrap">
    <button
      ref={triggerRef}
      type="button"
      className={`group-whom${answer.mode === "all" ? " is-all" : ""}`}
      aria-label={`谁来答：${label}`}
      aria-haspopup="menu"
      aria-expanded={open}
      onClick={() => setOpen((value) => !value)}
      onKeyDown={(event) => {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          event.preventDefault();
          setOpen(true);
        }
      }}
    >
      {answer.mode === "all" ? (
        <span className="group-avatar-pack" aria-hidden="true">
          {members.slice(0, 4).map((bot) => <AgentAvatar key={str(bot.id)} bot={bot} allBots={bots} size={20}/>)}
        </span>
      ) : answerBots.length ? (
        <span className="group-avatar-pack" aria-hidden="true">
          {answerBots.slice(0, 3).map((bot) => <AgentAvatar key={str(bot.id)} bot={bot} allBots={bots} size={20}/>)}
        </span>
      ) : null}
      <span className="group-whom-text">{label}</span>
      <ChevronDown size={13} className="group-whom-caret" aria-hidden="true"/>
    </button>
    {open ? <div ref={menuRef} popover="manual" className="composer-popover group-whom-menu" role="menu" aria-label="谁来答" onKeyDown={(event) => handleMenuKeyDown(event, () => setOpen(false))}>
      {allowDiscuss ? <button type="button" role="menuitemradio" aria-checked={answer.mode === "all"} onClick={() => choose("all")}>
        <span className="group-avatar-pack" aria-hidden="true">
          {members.slice(0, 4).map((bot) => <AgentAvatar key={str(bot.id)} bot={bot} allBots={bots} size={22}/>)}
        </span>
        <span className="group-whom-copy">
          <span className="group-whom-label">大家都说说</span>
          <small>各说一条，{str(lead.name)}收尾</small>
        </span>
        {answer.mode === "all" ? <Check size={16} className="group-whom-check" aria-hidden="true"/> : null}
      </button> : null}
      {members.map((bot) => {
        const botId = str(bot.id);
        const checked = answer.mode === "members" && answer.displayIds.length === 1 && answer.displayIds[0] === botId;
        return <button key={botId} type="button" role="menuitemradio" aria-checked={checked} onClick={() => choose(botId)}>
          <AgentAvatar bot={bot} allBots={bots} size={26}/>
          <span className="group-whom-copy"><span className="group-whom-label">{str(bot.name)}</span></span>
          {checked ? <Check size={16} className="group-whom-check" aria-hidden="true"/> : null}
        </button>;
      })}
    </div> : null}
  </div>;
}

function GroupComposer({ composer, groupId, name, members, bots, leadId, canDiscuss, mention, nextWork, clearWork, quote, clearQuote, onSend, onStop, stopping, onError }: {
  composer: RefObject<HTMLTextAreaElement | null>;
  groupId: string; name: string; members: RecordRow[]; bots: RecordRow[]; leadId: string | null; canDiscuss: boolean;
  /** Set here so an avatar in the conversation can put its name into the field. */
  mention: RefObject<(bot: RecordRow) => void>;
  nextWork?: GroupBoardWork; clearWork(): void;
  quote?: GroupMessage; clearQuote(): void; onError(message: string): void;
  onSend(text: string, mentions: string[], files: GroupFile[], discuss?: GroupDiscuss): void; onStop?: () => void; stopping: boolean;
}) {
  const field = composer, fileInput = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState("");
  const [caret, setCaret] = useState(0);
  const [picked, setPicked] = useState<string[]>([]);
  const [target, setTarget] = useState<WhoTarget>("auto");
  const [choice, setChoice] = useState(0);
  const [dismissed, setDismissed] = useState("");
  const [files, setFiles] = useState<GroupFile[]>([]);
  const [uploading, setUploading] = useState(0);
  const [dictating, setDictating] = useState(false);
  const imeEndedAt = useRef(0);
  const caretAfter = useRef<number | undefined>(undefined);
  useComposerAutosize(field, draft, groupId, "parent");
  const roster = useMemo(() => members.map((bot) => ({ id: str(bot.id), name: str(bot.name) })), [members]);
  const memberIds = useMemo(() => roster.map((member) => member.id), [roster]);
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
  useEffect(() => {
    if (quote) {
      setTarget("auto");
      field.current?.focus({ preventScroll: true });
    }
  }, [quote]);
  useEffect(() => {
    if (target === "all" && (!canDiscuss || memberIds.length < 2 || !leadId)) setTarget("auto");
  }, [target, canDiscuss, memberIds.length, leadId]);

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
  // Who will answer, by the same rule Core uses: discuss or explicit choice, @mentions, quoted Bot, else lead.
  const written = mentionedMembers(draft, roster, picked);
  const answer = resolveAnswerers({
    target,
    written,
    quoteSenderId: quote?.senderId,
    memberIds,
    leadId,
    canDiscuss,
  });
  const soloAnswerer = answer.mode === "members" && answer.displayIds.length === 1
    ? members.find((bot) => str(bot.id) === answer.displayIds[0])
    : undefined;
  const placeholder = answer.mode === "all"
    ? "说个想法，听听大家的…"
    : soloAnswerer
      ? `问 ${str(soloAnswerer.name)}…`
      : `给 ${name} 发消息…`;
  const ready = (!!draft.trim() || files.length > 0) && !uploading && !dictating;
  const submit = (event?: FormEvent) => {
    event?.preventDefault();
    if (!ready) return;
    const text = draft.trim();
    const finalPlan = resolveAnswerers({
      target,
      written: mentionedMembers(text, roster, picked),
      quoteSenderId: quote?.senderId,
      memberIds,
      leadId,
      canDiscuss,
    });
    onSend(text, finalPlan.mentions, files, finalPlan.discuss);
    setDraft("");
    setCaret(0);
    setPicked([]);
    setTarget("auto");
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
    {nextWork ? <div className="quote-bar group-work-choice">
      <ClipboardList size={16} aria-hidden="true"/>
      <div role="status"><strong>{boardText("groupBoard.work.next")}</strong><span title={formatWorkTitle(nextWork)}>{formatWorkTitle(nextWork)}</span></div>
      <button type="button" aria-label={boardText("groupBoard.work.cancel")} onClick={() => { clearWork(); field.current?.focus({ preventScroll: true }); }}><X size={16}/></button>
    </div> : null}
    {quote ? <div className="quote-bar"><div><strong>引用 {quote.senderId ? quote.author : "我"}</strong><span>{cleanGroupPreview(quote.content).slice(0, 140)}</span></div><button type="button" aria-label="取消引用" onClick={clearQuote}><X size={14}/></button></div> : null}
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
      <textarea ref={field} rows={1} value={draft} aria-label="群消息" placeholder={placeholder}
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
        <WhoMenu members={members} bots={bots} leadId={leadId} canDiscuss={canDiscuss} answer={answer} onSelect={setTarget} focusField={() => field.current?.focus({ preventScroll: true })}/>
        <DictationButton field={field} change={setDraft} error={onError} activeChange={setDictating} send={submit} canSend={!uploading}/>
        {onStop && !draft.trim() && !files.length
          ? <button type="button" className="send stop" aria-label="停止回复" title="停止回复" disabled={stopping} onClick={onStop}><Square size={12} fill="currentColor" strokeWidth={0}/></button>
          : <button className="send" aria-label="发送消息" disabled={!ready} onMouseDown={(event) => event.preventDefault()}><ArrowUp size={19}/></button>}
      </div>
    </form>
  </div>;
}
