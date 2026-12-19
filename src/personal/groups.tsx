import { DictationButton } from "./dictation/DictationButton";
import { Select } from "./ui";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AtSign, Check, ChevronLeft, MoreHorizontal, Paperclip, Send, Shield } from "lucide-react";
import { useTranscriptScroll } from "../lib/bottom-follow";
import { api, desktop, str, type RecordRow, type State } from "./api";
import { AgentAvatar } from "./components/AgentAvatar";
import { UserAvatar } from "./components/UserAvatar";
import {
  type PersonalGroup,
  type GroupHistory,
  type GroupMessage,
  type GroupFile,
} from "../../shared/personal-groups";
import "./groups.css";
import { messageActionTarget, MessageSelectionBar, SelectableMessage, useMessageActions } from "./components/MessageSelection";

type Input = Record<string, unknown>;
async function groupApi<T>(op: string, input: Input = {}, signal?: AbortSignal): Promise<T> {
  const result = await api<unknown>("groups/" + op, input, signal);
  const fields = result as Record<string, unknown> | null;
  if (
    (op === "list" && !Array.isArray(fields?.groups)) ||
    (op === "search" && !Array.isArray(result)) ||
    (op === "defaults" && (!fields?.rules || typeof fields.version !== "number")) ||
    (op === "history" && (!fields?.group || !Array.isArray(fields.messages) || !Array.isArray(fields.deliveries)))
  ) {
    throw new Error("当前 Core 未返回有效的群组数据");
  }
  return result as T;
}
function refreshGroups() {
  window.dispatchEvent(new Event("nex-group-change"));
}
function useGroupData<T>(op: string, input: Input, options?: { keepPreviousData?: boolean }) {
  const key = JSON.stringify(input);
  const keepPrevious = options?.keepPreviousData === true;
  const [result, setResult] = useState<{ key: string; sig: string; data: T }>();
  const [error, setError] = useState("");
  const lastSigRef = useRef<{ key: string; sig: string }>({ key: "", sig: "" });
  useEffect(() => {
    let closed = false;
    let current: AbortController | undefined;
    let queued = false;
    const load = () => {
      if (current) {
        queued = true;
        return;
      }
      const controller = new AbortController();
      current = controller;
      void groupApi<T>(op, JSON.parse(key), controller.signal)
        .then((data) => {
          if (!closed && !controller.signal.aborted) {
            const sig = JSON.stringify(data);
            if (lastSigRef.current.key !== key || lastSigRef.current.sig !== sig) {
              lastSigRef.current = { key, sig };
              setResult({ key, sig, data });
            }
            setError("");
          }
        })
        .catch((e) => {
          if (!closed && !controller.signal.aborted) {
            setError(String(e.message ?? e));
            if ([401, 403, 404].includes(e.status)) setResult(undefined);
          }
        })
        .finally(() => {
          current = undefined;
          if (!closed && queued) {
            queued = false;
            load();
          }
        });
    };
    const visible = () => {
      if (!document.hidden) load();
    };
    window.addEventListener("nex-group-change", load);
    document.addEventListener("visibilitychange", visible);
    const timer = window.setInterval(visible, 5000);
    load();
    return () => {
      closed = true;
      current?.abort();
      clearInterval(timer);
      window.removeEventListener("nex-group-change", load);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [key, op]);
  const data = result && (result.key === key || keepPrevious) ? result.data : undefined;
  return { data, error };
}

function GroupAvatar({
  group,
  bots,
  initial,
  size = 38,
}: {
  group: Pick<PersonalGroup, "memberIds">;
  bots: RecordRow[];
  initial: string;
  size?: number;
}) {
  const members = [null, ...group.memberIds.slice(0, 8)];
  const columns = members.length < 2 ? 1 : members.length <= 4 ? 2 : 3;
  const cell = Math.floor((size - 4 - columns) / columns);
  const cells = members.map((member) => (
    <span
      key={member ?? "me"}
      className="group-avatar-cell"
      title={member ? undefined : initial}
      style={{ width: cell, height: cell, fontSize: cell * 0.6 }}
    >
      {member ? (
        <AgentAvatar bot={bots.find((b) => b.id === member)} allBots={bots} size={cell} />
      ) : (
        <UserAvatar size={cell} animated={false}/>
      )}
    </span>
  ));
  return (
    <span className="group-avatar" style={{ width: size, height: size }} aria-hidden="true">
      {members.length === 3 ? (
        <>
          <span>{cells[0]}</span>
          <span>{cells.slice(1)}</span>
        </>
      ) : (
        Array.from({ length: Math.ceil(cells.length / columns) }, (_, i) => (
          <span key={i}>{cells.slice(i * columns, (i + 1) * columns)}</span>
        ))
      )}
    </span>
  );
}

interface SearchHit {
  groupId: string;
  name: string;
  seq: number;
  content: string;
}
function GroupSearch({
  query,
  open,
  groups,
  bots,
  initial,
}: {
  query: string;
  open(id: string, seq?: number): void;
  groups: PersonalGroup[];
  bots: RecordRow[];
  initial: string;
}) {
  const { data } = useGroupData<SearchHit[]>("search", { query });
  return (
    <>
      {data?.map((hit) => (
        <button key={hit.seq} className="contact-item" onClick={() => open(hit.groupId, hit.seq)}>
          <GroupAvatar
            group={{ memberIds: groups.find((g) => g.id === hit.groupId)?.memberIds ?? [] }}
            bots={bots}
            initial={initial}
          />
          <span className="contact-item-copy">
            <strong>{hit.name}</strong>
            <small>{hit.content.slice(0, 90)}</small>
          </span>
        </button>
      ))}
    </>
  );
}

export function GroupContacts({
  state,
  initial,
  selected,
  query,
  collapsed,
  open,
}: {
  state: State;
  initial: string;
  selected?: string;
  query: string;
  collapsed: boolean;
  open(id: string, seq?: number): void;
}) {
  const { data } = useGroupData<{ groups: PersonalGroup[] }>("list", {});
  const groups =
    data?.groups.filter((g) => !query || g.name.toLocaleLowerCase().includes(query.toLocaleLowerCase())) ?? [];
  return (
    <>
      {!!groups.length && (
        <section>
          {!collapsed && <div className="sidebar-section-title">群组</div>}
          {groups.map((g) => (
            <button
              key={g.id}
              className={`contact-item ${selected === g.id ? "is-selected" : ""}`}
              title={g.name}
              onClick={() => open(g.id)}
            >
              <GroupAvatar group={g} bots={state.bots} initial={initial} />
              {!collapsed && (
                <span className="contact-item-copy">
                  <strong>{g.name}</strong>
                  <span className="contact-item-preview">
                    {g.archived ? "已归档" : g.preview}
                    {g.unread > 0 && <b className="contact-unread">{g.unread}</b>}
                  </span>
                </span>
              )}
            </button>
          ))}
        </section>
      )}
      {query.trim() && (
        <GroupSearch query={query.trim()} open={open} groups={data?.groups ?? []} bots={state.bots} initial={initial} />
      )}
    </>
  );
}

function People({ bots, selected, change }: { bots: RecordRow[]; selected: string[]; change(ids: string[]): void }) {
  return (
    <div className="group-people">
      {bots.map((bot) => (
        <label key={bot.id} title={str(bot.instructions)}>
          <input
            type="checkbox"
            checked={selected.includes(str(bot.id))}
            onChange={(e) =>
              change(e.target.checked ? [...selected, str(bot.id)] : selected.filter((k) => k !== bot.id))
            }
          />
          <AgentAvatar bot={bot} allBots={bots} size={24} />
          {bot.name}
          {bots.some((b) => b.id !== bot.id && b.name === bot.name) && (
            <small>{str(bot.instructions).slice(0, 24) || str(bot.id).slice(-6)}</small>
          )}
        </label>
      ))}
    </div>
  );
}

function GroupEditor({
  group,
  bots,
  exit,
  saved,
  initial,
}: {
  group?: PersonalGroup;
  bots: RecordRow[];
  exit(): void;
  saved(id?: string): void;
  initial: string;
}) {
  const [version] = useState(group?.version);
  const [name, setName] = useState(group?.name ?? ""),
    [members, setMembers] = useState(group?.memberIds ?? []);
  const [managers, setManagers] = useState(group?.managerIds ?? []);
  const [busy, setBusy] = useState(false),
    [error, setError] = useState(""),
    [deleting, setDeleting] = useState(false);
  const opKey = useRef<{ digest: string; key: string } | null>(null);
  async function change(op: string, fields: Input, removed = false) {
    if (busy) return;
    const body = { ...(group ? { groupId: group.id, version } : {}), ...fields };
    const digest = JSON.stringify([op, body]);
    if (opKey.current?.digest !== digest) opKey.current = { digest, key: crypto.randomUUID() };
    setBusy(true);
    setError("");
    try {
      const result = await groupApi<{ id: string }>(op, { ...body, clientId: opKey.current.key });
      opKey.current = null;
      refreshGroups();
      saved(removed ? undefined : result.id);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }
  function toggleMember(id: string) {
    if (busy) return;
    setMembers((prev) => {
      if (prev.includes(id)) {
        setManagers((mgrs) => mgrs.filter((m) => m !== id));
        return prev.filter((item) => item !== id);
      }
      return [...prev, id];
    });
  }
  function toggleManager(id: string) {
    if (busy) return;
    setManagers((prev) => (prev.includes(id) ? prev.filter((m) => m !== id) : [...prev, id]));
  }
  return (
    <div className="group-editor">
      <header>
        <button type="button" className="icon-button" aria-label="返回" onClick={exit}>
          <ChevronLeft size={22} aria-hidden="true" />
        </button>
        <GroupAvatar group={{ memberIds: members }} bots={bots} initial={initial} />
        <h2>{group ? "群资料" : "新建群组"}</h2>
      </header>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void change(group ? "update" : "create", {
            name: name.trim(),
            memberIds: members,
            managerIds: managers.filter((m) => members.includes(m)),
            ...(group ? {} : { rules: null }),
          });
        }}
      >
        <label className="group-editor-field">
          <span className="group-editor-cap">群名称</span>
          <input value={name} required maxLength={100} placeholder="输入群组名称" onChange={(e) => setName(e.target.value)} />
        </label>
        <div className="group-editor-field">
          <span className="group-editor-cap">
            <span>群成员</span>
            <small>已选 {members.length}</small>
          </span>
          <div className="group-roster">
            {bots.map((bot) => {
              const id = str(bot.id);
              const selected = members.includes(id);
              const isManager = selected && managers.includes(id);
              return (
                <div
                  key={id}
                  className={`group-roster-row${selected ? " is-selected" : ""}`}
                  role="checkbox"
                  aria-checked={selected}
                  tabIndex={0}
                  onClick={() => toggleMember(id)}
                  onKeyDown={(event) => {
                    if (event.key === " " || event.key === "Enter") {
                      event.preventDefault();
                      toggleMember(id);
                    }
                  }}
                >
                  <span className="group-roster-check" aria-hidden="true">
                    {selected ? <Check size={12} strokeWidth={3} /> : null}
                  </span>
                  <AgentAvatar bot={bot} allBots={bots} size={34} />
                  <span className="group-roster-name">{str(bot.name)}</span>
                  {selected ? (
                    <button
                      type="button"
                      className={`group-mgr-chip${isManager ? " is-on" : ""}`}
                      aria-pressed={isManager}
                      onClick={(event) => {
                        event.stopPropagation();
                        toggleManager(id);
                      }}
                    >
                      <Shield size={11} />
                      <span>{isManager ? "管理员" : "管理"}</span>
                    </button>
                  ) : null}
                </div>
              );
            })}
          </div>
        </div>
        <button disabled={busy || !name.trim()} className="group-primary">
          {group ? "保存" : "创建群组"}
        </button>
      </form>
      {group && (
        <div className="group-actions">
          <button disabled={busy} onClick={() => void change("update", { archived: !group.archived })}>
            {group.archived ? "恢复群" : "归档群"}
          </button>
          <button disabled={busy} onClick={() => (deleting ? void change("delete", {}, true) : setDeleting(true))}>
            {deleting ? "确认解散并删除群记录" : "解散群"}
          </button>
          {deleting && <button onClick={() => setDeleting(false)}>取消</button>}
        </div>
      )}
      {error && <p role="alert">{error}</p>}
    </div>
  );
}

const routeLabels: Record<string, string> = {
  pending: "Jev 正在选人",
  manual: "请 @ 助手",
  choose: "请选择回复助手",
  stopped: "已停止",
};
const deliveryLabels: Record<string, string> = {
  queued: "排队中",
  running: "处理中",
  waiting: "等待汇总",
  failed: "失败",
  stopped: "已停止",
  done: "已回复",
  paused: "已暂停",
  needs_reconciliation: "待核对",
  awaiting_approval: "等待批准",
};

function dataOf(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",")[1]);
    reader.onerror = () => reject(new Error("读取文件失败"));
    reader.readAsDataURL(file);
  });
}

function GroupChat({
  id,
  focus,
  bots,
  initial,
  menu,
  leave,
}: {
  id: string;
  focus?: number;
  bots: RecordRow[];
  initial: string;
  menu(): void;
  leave(): void;
}) {
  const [before, setBefore] = useState<number | undefined>(focus ? focus + 1 : undefined);
  useEffect(() => {
    setBefore(focus ? focus + 1 : undefined);
    setOlderPages([]);
    setOlderHasMore(null);
  }, [focus]);
  const [olderPages, setOlderPages] = useState<GroupMessage[]>([]);
  const [olderHasMore, setOlderHasMore] = useState<boolean | null>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [optimisticMessages, setOptimisticMessages] = useState<Array<GroupMessage & { afterSeq: number }>>([]);
  const [sendPinNonce, setSendPinNonce] = useState(0);
  const [selection,setSelection] = useState<Set<string> | null>(null);
  const { active: actionMessage, toggle: toggleActions } = useMessageActions(id, !!selection);
  const [deleted,setDeleted] = useState<string[]>([]);
  const { data, error: loadError } = useGroupData<GroupHistory>("history", { groupId: id, before }, { keepPreviousData: true });
  const field = useRef<HTMLTextAreaElement>(null);
  const [dictating, setDictating] = useState(false);
  const [editing, setEditing] = useState(false),
    [draft, setDraft] = useState(""),
    [targets, setTargets] = useState<string[]>([]);
  const [quote, setQuote] = useState<GroupMessage>(),
    [assign, setAssign] = useState<GroupMessage>(),
    [picking, setPicking] = useState(false);
  const [discuss, setDiscuss] = useState(false),
    [summary, setSummary] = useState(""),
    [files, setFiles] = useState<GroupFile[]>([]);
  const [error, setError] = useState(""),
    [busy, setBusy] = useState(false);
  const scrollRef = useRef<HTMLDivElement>(null),
    contentRef = useRef<HTMLDivElement>(null),
    op = useRef<{ digest: string; key: string } | null>(null);
  const scroll = useTranscriptScroll({ scrollRef, contentRef, observeKey: id });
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
    if (!data?.messages.length || !optimisticMessages.length) return;
    setOptimisticMessages((current) => {
      const next = current.filter((opt) => !data.messages.some((m) => !m.senderId && m.seq > opt.afterSeq && m.content === opt.content));
      return next.length === current.length ? current : next;
    });
  }, [data?.messages, optimisticMessages.length]);
  const combinedMessages = useMemo(() => {
    if (!data) return [];
    const seen = new Set<string>();
    const list: GroupMessage[] = [];
    for (const m of olderPages) {
      if (!seen.has(m.id) && !deleted.includes(m.id)) { seen.add(m.id); list.push(m); }
    }
    for (const m of data.messages) {
      if (!seen.has(m.id) && !deleted.includes(m.id)) { seen.add(m.id); list.push(m); }
    }
    for (const opt of optimisticMessages) {
      if (!data.messages.some((m) => !m.senderId && m.seq > opt.afterSeq && m.content === opt.content)) {
        list.push(opt);
      }
    }
    return list;
  }, [data, olderPages, deleted, optimisticMessages]);
  useLayoutEffect(() => {
    scroll.applyLayout();
  }, [combinedMessages.length, last, scroll.applyLayout]);
  useLayoutEffect(() => {
    if (sendPinNonce > 0) scroll.pinToBottom("auto");
  }, [sendPinNonce, scroll.pinToBottom]);
  const submit = useCallback(
    async (action: string, fields: Input, after?: () => void, onError?: () => void) => {
      if (busy) return;
      const digest = JSON.stringify([action, fields]);
      if (op.current?.digest !== digest) op.current = { digest, key: crypto.randomUUID() };
      setBusy(true);
      setError("");
      try {
        await groupApi(action, { ...fields, groupId: id, clientId: op.current.key });
        op.current = null;
        after?.();
        refreshGroups();
      } catch (e) {
        setError((e as Error).message);
        onError?.();
      } finally {
        setBusy(false);
      }
    },
    [busy, id],
  );
  if (!data)
    return (
      <div className="group-editor">
        <button onClick={menu}>联系人</button>
        <p>{loadError || "正在加载群聊…"}</p>
      </div>
    );
  const group = data.group,
    active = bots.filter((b) => group.memberIds.includes(str(b.id)));
  if (editing)
    return (
      <GroupEditor
        key={group.id}
        group={group}
        bots={bots}
        initial={initial}
        exit={() => setEditing(false)}
        saved={(result) => (result ? setEditing(false) : leave())}
      />
    );
  const messages = combinedMessages;
  const hasMoreOlder = olderHasMore ?? data.hasMore;
  async function loadOlderMessages() {
    if (loadingOlder || !messages.length) return;
    const earliestSeq = messages[0]!.seq;
    if (!earliestSeq) return;
    setLoadingOlder(true);
    setError("");
    try {
      const page = await groupApi<GroupHistory>("history", { groupId: id, before: earliestSeq });
      scroll.capturePrependAnchor();
      setOlderPages((prev) => {
        const existingIds = new Set(prev.map((m) => m.id));
        const fresh = page.messages.filter((m) => !existingIds.has(m.id));
        return fresh.length ? [...fresh, ...prev] : prev;
      });
      setOlderHasMore(page.hasMore);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setLoadingOlder(false);
    }
  }
  async function jumpToQuote(messageId: string) {
    const element = document.getElementById("group-message-" + messageId);
    if (element) {
      scroll.detach();
      element.scrollIntoView({ block: "center" });
      return;
    }
    try {
      const page = await groupApi<GroupHistory>("history", { groupId: id, through: messageId, limit: 1 });
      if (page.messages.length) {
        setOlderPages([]);
        setOlderHasMore(null);
        setBefore(page.messages[0].seq + 1);
      }
    } catch (e) {
      setError((e as Error).message);
    }
  }
  const nameOf = (bot: string) => str(bots.find((b) => b.id === bot)?.name) || "已离群助手";
  const clear = () => {
    setDraft("");
    setTargets([]);
    setQuote(undefined);
    setAssign(undefined);
    setFiles([]);
    setPicking(false);
    setDiscuss(false);
    setSummary("");
    setBefore(undefined);
    setOlderPages([]);
    setOlderHasMore(null);
  };
  const send = () => {
    if (dictating) return;
    const keepFocus = document.activeElement === field.current;
    if (assign) {
      void submit("mention", { messageId: assign.id, mentions: targets }, () => {
        setAssign(undefined);
        setPicking(false);
        setTargets([]);
      });
      return;
    }
    const content = draft;
    const mentions = targets;
    const quoteId = quote?.id;
    const attachedFiles = files;
    const tempId = "optimistic:" + crypto.randomUUID();
    const afterSeq = data.messages.at(-1)?.seq ?? 0;
    const optimistic: GroupMessage & { afterSeq: number } = {
      id: tempId,
      rootId: tempId,
      afterSeq,
      seq: afterSeq + 1,
      senderId: null,
      author: initial || "我",
      content,
      mentions,
      quoteId: quoteId ?? null,
      files: attachedFiles,
      route: "pending",
      note: "",
    };
    setOptimisticMessages((prev) => [...prev, optimistic]);
    setSendPinNonce((n) => n + 1);
    const savedDraft = draft;
    const savedTargets = targets;
    const savedQuote = quote;
    const savedFiles = files;
    clear();
    if (keepFocus) field.current?.focus({ preventScroll: true });
    void submit(
      "send",
      {
        content,
        mentions,
        quoteId,
        fileIds: attachedFiles.map((f) => f.id),
        summaryBotId: discuss ? summary : undefined,
      },
      undefined,
      () => {
        setOptimisticMessages((prev) => prev.filter((item) => item.id !== tempId));
        setDraft((cur) => cur || savedDraft);
        setTargets((cur) => (cur.length ? cur : savedTargets));
        setQuote((cur) => cur ?? savedQuote);
        setFiles((cur) => (cur.length ? cur : savedFiles));
      },
    );
  };
  const upload = async (items: FileList | null) => {
    if (!items) return;
    setBusy(true);
    setError("");
    try {
      if (files.length + items.length > 5) throw new Error("每条消息最多五个文件");
      for (const f of Array.from(items)) {
        if (f.size > 25 * 1024 * 1024) throw new Error("文件过大");
        const result = await groupApi<GroupFile>("upload", { groupId: id, name: f.name, data: await dataOf(f) });
        setFiles((prev) => [...prev, result]);
      }
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const download = async (file: GroupFile) => {
    try {
      const r = await groupApi<{ data: string; mime: string }>("file", { groupId: id, attachmentId: file.id });
      const blob = new Blob([Uint8Array.from(atob(r.data), (ch) => ch.charCodeAt(0))], { type: r.mime }),
        url = URL.createObjectURL(blob),
        a = document.createElement("a");
      a.href = url;
      a.download = file.name;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 30000);
    } catch (e) {
      setError((e as Error).message);
    }
  };
  return (
    <div className="group-chat">
      <header>
        <button type="button" className="icon-button mobile-menu" aria-label="返回助手列表" onClick={menu}>
          <ChevronLeft size={22} aria-hidden="true" />
        </button>
        <GroupAvatar group={group} bots={bots} initial={initial} />
        <button className="group-heading" onClick={() => setEditing(true)}>
          <strong>{group.name}</strong>
          <small>{group.memberIds.length + 1} 位成员</small>
        </button>
        <button className="icon-button" onClick={() => setEditing(true)} aria-label="群资料">
          <MoreHorizontal />
        </button>
      </header>
      <div
        className="group-history"
        ref={scrollRef}
        onScroll={scroll.onScroll}
      >
        <div ref={contentRef}>
        {hasMoreOlder && (
          <button
            disabled={loadingOlder}
            onClick={() => void loadOlderMessages()}
          >
            {loadingOlder ? "正在加载…" : "较早消息"}
          </button>
        )}
        {before && (
          <button
            onClick={() => {
              setBefore(undefined);
              setOlderPages([]);
              setOlderHasMore(null);
              scroll.pinToBottom("auto");
            }}
          >
            返回最新消息
          </button>
        )}
        {messages.map((m) => (
          <SelectableMessage key={m.id} id={m.id} selection={selection} toggle={id => setSelection(current => {
            const next = new Set(current);
            if (next.has(id)) next.delete(id); else next.add(id);
            return next;
          })}>
          <article id={"group-message-" + m.id} data-mine={!m.senderId} {...messageActionTarget(m.id, actionMessage === m.id, toggleActions)}>
            <strong className="group-author">
              {m.senderId && <AgentAvatar bot={bots.find((b) => b.id === m.senderId)} allBots={bots} size={22} />}{" "}
              {m.author}
            </strong>
            {m.quoteId && (
              <button className="group-quote" onClick={() => void jumpToQuote(m.quoteId!)}>
                ↳ {messages.find((x) => x.id === m.quoteId)?.content.slice(0, 100) || "引用消息"}
              </button>
            )}
            {!!m.mentions.length && <small>{m.mentions.map((b) => "@" + nameOf(b)).join("　")}</small>}
            <p>{m.content}</p>
            {m.files.map((f) => (
              <button key={f.id} onClick={() => void download(f)}>
                <Paperclip size={12} />
                {f.name}
              </button>
            ))}
            <div className="group-actions">
              <small>{m.note || routeLabels[m.route]}</small>
              {actionMessage === m.id && <button onClick={() => { setQuote(m); toggleActions(m.id); }}>引用</button>}
              {!group.archived && !m.senderId && ["quiet", "manual", "choose", "pending"].includes(m.route) && (
                <button
                  onClick={() => {
                    setAssign(m);
                    setTargets([]);
                    setPicking(true);
                  }}
                >
                  补 @
                </button>
              )}
            </div>
            {data.deliveries
              .filter((d) => d.messageId === m.id)
              .map((d) => (
                <div className="group-actions" key={d.id}>
                  <small>
                    {nameOf(d.botId)} · {deliveryLabels[d.status]} {d.detail}
                  </small>
                  {["running", "queued", "paused", "needs_reconciliation", "awaiting_approval"].includes(d.status) && (
                    <button disabled={busy} onClick={() => void submit("stop", { messageId: m.id, deliveryId: d.id })}>
                      停止
                    </button>
                  )}
                  {d.status === "paused" && (
                    <button
                      disabled={busy}
                      onClick={() => void submit("resume", { messageId: m.id, deliveryId: d.id })}
                    >
                      继续
                    </button>
                  )}
                  {d.status === "failed" && (
                    <button disabled={busy} onClick={() => void submit("retry", { messageId: m.id, deliveryId: d.id })}>
                      重试
                    </button>
                  )}
                  {d.stage === "summary" && d.status === "waiting" && (
                    <button disabled={busy} onClick={() => void submit("summarize", { messageId: m.id })}>
                      汇总已有回复
                    </button>
                  )}
                </div>
              ))}
            {(m.route === "pending" ||
              data.deliveries.some(
                (d) =>
                  d.messageId === m.id &&
                  ["running", "queued", "paused", "awaiting_approval", "needs_reconciliation", "waiting"].includes(
                    d.status,
                  ),
              )) && (
              <button disabled={busy} onClick={() => void submit("stop", { messageId: m.id })}>
                停止本轮
              </button>
            )}
          </article>
          </SelectableMessage>
        ))}
        </div>
      </div>
      {selection ? <MessageSelectionBar groupId={id} ids={messages.filter(m => selection.has(m.id)).map(m => m.id)}
        close={() => setSelection(null)} updated={refreshGroups} deleted={ids => {
          setDeleted(previous => [...previous,...ids]);
          if (quote && ids.includes(quote.id)) setQuote(undefined);
          if (assign && ids.includes(assign.id)) setAssign(undefined);
        }}/> : group.archived ? (
        <p>已归档</p>
      ) : (
        <div className="group-compose">
          {(quote || assign) && (
            <div>
              {assign ? "指定接手助手" : "引用"} · {(assign || quote)?.content.slice(0, 70)}{" "}
              <button
                onClick={() => {
                  setQuote(undefined);
                  setAssign(undefined);
                }}
              >
                取消
              </button>
            </div>
          )}
          {picking && <People bots={active} selected={targets} change={setTargets} />}
          {discuss && (
            <label>
              汇总人{" "}
              <Select value={summary} onChange={setSummary} options={[
                { value: "", label: "选择助手" },
                ...active.map(bot => ({ value: str(bot.id), label: str(bot.name) })),
              ]}/>
            </label>
          )}
          {targets.length > 0 && <small>{targets.map((b) => "@" + nameOf(b)).join("　")}</small>}
          {files.map((f) => (
            <button key={f.id} onClick={() => setFiles(files.filter((x) => x.id !== f.id))}>
              {f.name} ×
            </button>
          ))}
          {!assign && (
            <textarea ref={field}
              value={draft}
              placeholder={data.manualOnly ? "自动分配暂不可用，请 @ 助手" : "发消息或 @ 助手"}
              onChange={(e) => {
                setDraft(e.target.value);
                if (e.target.value.endsWith("@")) setPicking(true);
              }}
            />
          )}
          <div className="group-actions">
            <button aria-label="点名助手" onClick={() => setPicking(!picking)}>
              <AtSign size={17} />
            </button>
            {!assign && (
              <>
                <label className="group-file">
                  <Paperclip size={17} />
                  <input
                    aria-label="添加群文件"
                    type="file"
                    multiple
                    disabled={busy}
                    onChange={(e) => {
                      void upload(e.target.files);
                      e.target.value = "";
                    }}
                  />
                </label>
                <button
                  onClick={() => {
                    setDiscuss(!discuss);
                    setPicking(!discuss);
                  }}
                >
                  {discuss ? "取消讨论" : "讨论一轮"}
                </button>
              </>
            )}
            {!assign && <DictationButton key={id} field={field} change={setDraft} error={setError} disabled={busy} activeChange={setDictating}
              send={send} canSend={!discuss || Boolean(summary && targets.length)}/>}
            <button
              className="group-primary"
              aria-label="发送"
              disabled={
                dictating || busy ||
                (assign
                  ? !targets.length
                  : (!draft.trim() && !files.length) || (discuss && (!summary || !targets.length)))
              }
              onMouseDown={(event) => event.preventDefault()}
              onClick={send}
            >
              <Send size={16} />
            </button>
          </div>
        </div>
      )}
      {(error || loadError) && <p role="alert">{error || loadError}</p>}
    </div>
  );
}

export function GroupWorkspace({
  id,
  focus,
  state,
  initial,
  sidebar,
  overlay,
  menu,
  open,
  leave,
  dark,
  collapsed,
}: {
  id?: string;
  focus?: number;
  state: State;
  initial: string;
  sidebar: ReactNode;
  overlay: ReactNode;
  menu(): void;
  open(id: string): void;
  leave(): void;
  dark: boolean;
  collapsed: boolean;
}) {
  return (
    <div className="workspace-stage" data-shell={desktop?.mode === "client" ? "1" : "0"} data-dark={dark ? "1" : "0"}>
      <div
        className="app rk-workspace group-workspace"
        data-page="groups"
        data-theme="studio"
        data-right="closed"
        data-left={collapsed ? "closed" : "open"}
        data-dark={dark ? "1" : "0"}
      >
        {sidebar}
        <main>
          {id ? (
            <GroupChat
              key={id}
              id={id}
              focus={focus}
              initial={initial}
              bots={state.bots}
              menu={menu}
              leave={leave}
            />
          ) : (
            <GroupEditor bots={state.bots} initial={initial} exit={leave} saved={(id) => id && open(id)} />
          )}
        </main>
        {overlay}
      </div>
    </div>
  );
}
