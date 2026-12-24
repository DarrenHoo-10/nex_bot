import { LibraryEditor, type EditTarget, type LeaveRef } from "./LibraryEditor";
import { withoutWikiMarkup } from "../../shared/library-content";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode, type RefObject } from "react";
import { ArrowLeft, ChevronLeft, FileText, Layers, List, LockKeyhole, MessageSquare, RefreshCw, Search, Settings, Table2, UserRound, X } from "lucide-react";
import type { LibraryBook, LibraryChapter, LibraryReadingUpdate, MemoryLibraryItem, MemoryLibrarySnapshot, MemoryShelf } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { LibraryReader } from "./LibraryReader";
import { LibraryShelf } from "./LibraryShelf";
import { PRIVACY_CHANGE } from "./workspace-sync";
import {
  fullDate, Highlight, LibraryStatus, origins, postLibrary, shortDate, statusOf, useLibraryControls, useLibrarySettings,
  type LibraryControls, type ReadingTarget,
} from "./library-ui";
import { ConfirmDialog } from "./ui/Dialog";
import { SegmentedControl } from "./ui/motion";
import { SortHeader, Tag, useSortedRows, type SortValue, type TagTone } from "./ui/records-table";

interface Props {
  leaveRef: LeaveRef;
  backRef: RefObject<(() => boolean) | undefined>;
  /** NexBot's account row for the shelf's rail; `compact` when the rail is folded. */
  account(compact: boolean): ReactNode;
  /** NexBot's appearance; the library has none of its own. */
  dark: boolean;
  blocked: boolean;
  onExit(): void;
  onSettings(): void;
  initialTarget?: MemoryTarget;
}
/** `fromReply`: opened from a reply's reference card, so going back returns to the conversation. */
interface MemoryTarget { selectedId?: string; pending?: boolean; itemId?: string; query?: string; fromReply?: boolean }

// The entire tree is keyed by session and Core in AgentDesktop. Withdrawn memory is read again in place.
export function MemoryLibrary({ backRef, leaveRef, account, dark, blocked, onExit, onSettings, initialTarget }: Props) {
  const [shelf, setShelf] = useState<MemoryShelf | null>(); // null: pre-shelf Core
  const [failure, setFailure] = useState("");
  const [notice, setNotice] = useState("");
  const [refreshId, setRefreshId] = useState(0);
  const [editor, setEditor] = useState<EditTarget>();
  const [stack, setStack] = useState<ReadingTarget[]>([]);
  const deferredDocument = initialTarget?.selectedId?.startsWith("document:") ? initialTarget : undefined;
  const [memories, setMemories] = useState<MemoryTarget | undefined>(deferredDocument ? undefined : initialTarget);
  const wanted = useRef(deferredDocument);
  const controls = useRef<LibraryControls["current"]>(undefined);
  const writes = useRef(new AbortController());
  const shelfRead = useRef<AbortController | undefined>(undefined);
  const initialized = useRef(false);
  const prefs = useLibrarySettings();
  const refresh = useCallback(() => setRefreshId(value => value + 1), []);
  const target = stack.at(-1);
  const summary = shelf?.books.find(book => book.id === target?.bookId);

  useLayoutEffect(() => {
    const controller = new AbortController();
    writes.current = controller;
    return () => controller.abort();
  }, []);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const foreground = () => {
      clearTimeout(timer);
      if (!document.hidden) timer = setTimeout(refresh, 120);
    };
    window.addEventListener("focus", foreground);
    window.addEventListener(PRIVACY_CHANGE, foreground);
    document.addEventListener("visibilitychange", foreground);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("focus", foreground);
      window.removeEventListener(PRIVACY_CHANGE, foreground);
      document.removeEventListener("visibilitychange", foreground);
    };
  }, [refresh]);

  const watchShelf = !!shelf && !memories && !editor;
  useEffect(() => {
    if (!watchShelf) return;
    const timer = setInterval(() => { if (!document.hidden) refresh(); }, 35_000);
    return () => clearInterval(timer);
  }, [watchShelf, refresh]);

  const fail = useCallback((error: unknown) => {
    shelfRead.current?.abort();
    setNotice("");
    setStack([]);
    setMemories(undefined);
    setShelf(undefined);
    setFailure(userErrorText(error, "知识库读取失败"));
  }, []);
  const checkAccess = useCallback((error: unknown) => {
    if (statusOf(error) !== 401 && statusOf(error) !== 403) return false;
    fail(error);
    return true;
  }, [fail]);

  useEffect(() => {
    if (editor) return;
    const controller = new AbortController();
    const { signal } = controller;
    shelfRead.current = controller;
    setFailure("");
    void api<MemoryShelf>("memory/library/shelf", undefined, signal).then(value => {
      if (signal.aborted) return;
      if (value.needsBaseline && !initialized.current) {
        initialized.current = true;
        const lifetime = writes.current.signal;
        void postLibrary("reading-state", { initialize: value.revision }, lifetime).catch((error: unknown) => {
          if (!lifetime.aborted && !checkAccess(error)) initialized.current = false;
        });
      }
      setShelf(value);
      // A page chosen in Settings opens in its book, laid out, not as raw text among the memories.
      const pendingTarget = wanted.current;
      wanted.current = undefined;
      const documentId = pendingTarget?.selectedId?.slice("document:".length);
      const book = documentId ? value.books.find(entry => entry.chapters.some(chapter => chapter.documentId === documentId)) : undefined;
      if (book) {
        setMemories(undefined);
        setStack([{ bookId: book.id, chapterId: book.chapters.find(chapter => chapter.documentId === documentId)!.id }]);
      } else {
        if (pendingTarget) setMemories(pendingTarget);
        setStack(entries => entries.filter(entry => value.books.some(item => item.id === entry.bookId)));
      }
    }).catch((error: unknown) => {
      if (signal.aborted) return;
      if (statusOf(error) === 404) {
        setStack([]);
        setMemories(undefined);
        setShelf(null);
      } else fail(error);
    });
    return () => controller.abort();
  }, [refreshId, fail, checkAccess, editor]);

  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => setNotice(""), 3500);
    return () => clearTimeout(timer);
  }, [notice]);

  const update = useCallback(async (change: LibraryReadingUpdate) => {
    const { signal } = writes.current;
    try {
      await postLibrary("reading-state", change, signal);
      if (signal.aborted) return false;
      setShelf(previous => previous && ({ ...previous, books: previous.books.map(book => {
        if (book.id !== change.bookId || !book.chapters.some(c => c.id === change.chapterId && c.revision === change.revision)) return book;
        return {
          ...book, position: change.position ? { ...change.position, chapterId: change.chapterId } : book.position,
          chapters: book.chapters.map(chapter => chapter.id !== change.chapterId ? chapter : {
            ...chapter, saved: change.saved ?? chapter.saved, unread: change.seen ? false : chapter.unread,
          }),
        };
      }) }));
      return true;
    } catch (error) {
      if (signal.aborted || checkAccess(error)) return false;
      if (statusOf(error) === 409 || statusOf(error) === 404) refresh();
      setNotice(userErrorText(error, "阅读状态保存失败"));
      return false;
    }
  }, [checkAccess, refresh]);


  // A freshly opened book may be newer than the shelf. Retain metadata only.
  const opened = useCallback((book: LibraryBook, expectedRevision: string) => {
    setShelf(previous => previous && ({ ...previous, books: previous.books.map(item => {
      if (item.id !== book.id || item.revision !== expectedRevision) return item;
      return {
        id: book.id, title: book.title, revision: book.revision, scope: book.scope, updatedAt: book.updatedAt,
        cover: book.cover, position: book.position,
        ...(book.bookSlug ? { bookSlug: book.bookSlug } : {}),
        ...(book.wikiBook ? { wikiBook: true } : {}),
        ...(book.editable ? { editable: true } : {}),
        chapters: book.chapters.map(({ id, title, revision, updatedAt, contributors, saved, unread, documentId, pageSlug, version, summary, isIndex }) =>
          ({
            id, title, revision, updatedAt, contributors, saved, unread,
            ...(documentId ? { documentId } : {}),
            ...(pageSlug ? { pageSlug } : {}),
            ...(version !== undefined ? { version } : {}),
            ...(summary ? { summary } : {}),
            ...(isIndex ? { isIndex: true } : {}),
          })),
      };
    }) }));
  }, []);
  const openRelated = useCallback((restore: NonNullable<ReadingTarget["restore"]>, next: ReadingTarget) => {
    setStack(current => {
      const previous = current.at(-1);
      return previous ? [...current.slice(0, -1), { bookId: previous.bookId, restore }, next] : current;
    });
  }, []);
  const editPage = useCallback((restore: NonNullable<ReadingTarget["restore"]>, book: LibraryBook, chapter?: LibraryChapter) => {
    setStack(current => {
      const previous = current.at(-1);
      return [...current.slice(0, -1), { bookId: book.id, ...(previous?.query ? { query: previous.query } : {}), restore }];
    });
    setEditor({ book, chapter });
  }, []);
  const back = () => {
    if (controls.current?.back()) return true;
    if (target) setStack(current => current.slice(0, -1));
    else if (memories && !memories.fromReply) setMemories(undefined);
    else return false;
    return true;
  };
  useLayoutEffect(() => {
    backRef.current = back;
    return () => { backRef.current = undefined; };
  });
  useEffect(() => {
    if (blocked) return;
    const keyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || event.altKey || document.querySelector("dialog[open]")) return;
      if (event.key === "Escape") {
        event.preventDefault();
        if (!back()) onExit();
        return;
      }
      const isFind = (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f";
      if (editor) return;
      const slash = event.key === "/" && !event.ctrlKey && !event.metaKey && !(event.target instanceof HTMLInputElement);
      if ((isFind || slash) && controls.current) {
        event.preventDefault();
        controls.current.find();
      }
    };
    window.addEventListener("keydown", keyDown);
    return () => window.removeEventListener("keydown", keyDown);
  });

  return <section className="memory-library" aria-label="知识库" inert={blocked} data-library-dark={dark}>
    {shelf === undefined ? <div className="lib-gate">
      <button className="lib-link" type="button" onClick={onExit}><ArrowLeft size={17}/>返回 NexBot</button>
      <LibraryStatus error={failure} retry={refresh}/>
    </div> : <>
      {shelf && <LibraryShelf active={!target && !memories && !editor} shelf={shelf} controls={controls} account={account}
        onExit={onExit} onSettings={onSettings} create={() => setEditor({})} update={update} checkAccess={checkAccess}
        open={entry => setStack([entry])} browse={setMemories}/>}
      {(shelf === null || memories) && <MemoryBrowser key={shelf === null ? "legacy" : "all"} revision={refreshId} controls={controls}
        target={memories} onDeleted={refresh} onSettings={onSettings} onBack={shelf === null || memories?.fromReply ? onExit : () => setMemories(undefined)} checkAccess={checkAccess}/>}
      {editor && <LibraryEditor {...editor} controls={controls} leaveRef={leaveRef} settings={prefs}
        cancel={() => setEditor(undefined)}
        saved={next => {
          setStack(current => {
            const previous = current.at(-1);
            return [...current.slice(0, -1), { ...(previous?.query ? { query: previous.query } : {}), ...next }];
          });
          setEditor(undefined);
        }}/>}
      {!editor && target && !summary && <LibraryStatus/>}
      {!editor && target && summary && <LibraryReader edit={editPage} key={`${stack.length}:${target.bookId}`} target={target} summary={summary} blocked={blocked}
        controls={controls} settings={prefs} update={update} opened={opened} checkAccess={checkAccess} refresh={refresh}
        backLabel={stack.length > 1 ? "返回文档" : target.query ? "搜索结果" : target.chapterId ? "返回" : "书架"}
        close={() => setStack(current => current.slice(0, -1))}
        related={openRelated}/>}
    </>}
    {notice && <div className="lib-notice" role="alert">{notice}</div>}
  </section>;
}

const filters = { all: "全部", core: "核心", topic: "主题", fragment: "片段", document: "文档", pending: "待整理" };
type Filter = keyof typeof filters;
const types = {
  core: { label: "核心记忆", icon: UserRound }, topic: { label: "记忆主题", icon: Layers },
  fact: { label: "事实片段", icon: MessageSquare }, experience: { label: "助手经验", icon: MessageSquare },
  document: { label: "记忆文档", icon: FileText },
};

function scopeText(item: MemoryLibraryItem) {
  const names = item.assistants.join("、");
  if (item.scope === "restricted") return names ? `受限 · ${names}` : "受限";
  return item.scope === "workspace" ? "工作区共享" : names;
}

function searchMemories(items: MemoryLibraryItem[], filter: Filter, query: string) {
  const needle = query.trim().toLowerCase();
  const matches = (value: string) => value.toLowerCase().includes(needle);
  return items.flatMap(item => {
    const group = item.kind === "fact" || item.kind === "experience" ? "fragment" : item.kind;
    if (filter === "pending" ? !item.pending : filter !== "all" && group !== filter) return [];
    const evidence = needle && item.evidence.find(part => matches(part.content) || matches(part.assistant));
    const bodyMatch = needle ? item.content.toLowerCase().indexOf(needle) : -1;
    if (needle && bodyMatch < 0 && !evidence && !matches(item.title) && !matches(scopeText(item)) && !matches(origins[item.origin])) return [];
    const text = withoutWikiMarkup(bodyMatch >= 0 ? item.content : evidence ? evidence.content : item.preview ?? item.content);
    const offset = needle ? Math.max(0, text.toLowerCase().indexOf(needle) - 22) : 0;
    const snippet = offset > 0 ? `…${text.slice(offset)}` : text;
    return [{ item, snippet: snippet.slice(0, 190), showEvidence: !!evidence }];
  });
}

type MemoryResult = ReturnType<typeof searchMemories>[number];
type MemoryView = "list" | "table";
const VIEW_KEY = "nexbot.memoryView";
const KIND_TONE: Record<MemoryLibraryItem["kind"], TagTone> = { core: "ink", topic: "violet", fact: "amber", experience: "teal", document: "blue" };
const MEMORY_SORT: Record<"title" | "kind" | "owner" | "origin" | "updated", (row: MemoryResult) => SortValue> = {
  title: ({ item }) => item.title,
  kind: ({ item }) => types[item.kind].label,
  owner: ({ item }) => scopeText(item),
  origin: ({ item }) => item.origin === "core" ? undefined : origins[item.origin],
  updated: ({ item }) => item.updatedAt,
};

// The table view needs room for its columns; narrower screens keep the list.
const wideQuery = "(min-width: 900px)";
const subscribeWide = (onChange: () => void) => {
  const query = window.matchMedia?.(wideQuery);
  query?.addEventListener("change", onChange);
  return () => query?.removeEventListener("change", onChange);
};
const useWideLibrary = () => useSyncExternalStore(subscribeWide, () => window.matchMedia?.(wideQuery).matches ?? false);

function OwnerTags({ item }: { item: MemoryLibraryItem }) {
  if (item.scope === "workspace") return <Tag tone="green">工作区共享</Tag>;
  return <span className="rt-tags">
    {item.scope === "restricted" && <Tag tone="rose">受限</Tag>}
    {item.assistants.map(name => <Tag key={name} tone="gray"><span translate="no">{name}</span></Tag>)}
  </span>;
}

/** All memories as rows (§9.7): sortable by title, type, owner, source and date; a row opens beside the table. */
function MemoryTable({ results, currentId, query, open, order }: {
  order: ReturnType<typeof useSortedRows<MemoryResult, keyof typeof MEMORY_SORT>>;
  results: readonly MemoryResult[]; currentId?: string; query: string; open(id: string, from: HTMLButtonElement): void;
}) {
  const { sorted, sort, toggle } = order;
  const pending = results.filter(({ item }) => item.pending).length;
  return <div className="library-list library-table" role="region" aria-label="记忆表格">
    <table className="records-table">
      <thead><tr>
        <th className="rt-num" aria-label="序号">#</th>
        <SortHeader label="标题" column="title" sort={sort} toggle={toggle}/>
        <SortHeader label="类型" column="kind" sort={sort} toggle={toggle}/>
        <SortHeader label="归属" column="owner" sort={sort} toggle={toggle}/>
        <SortHeader label="来源" column="origin" sort={sort} toggle={toggle}/>
        <SortHeader label="更新" column="updated" sort={sort} toggle={toggle} numeric/>
      </tr></thead>
      <tbody>{sorted.map(({ item }, index) => {
        const { label, icon: Icon } = types[item.kind];
        return <tr key={item.id} aria-selected={item.id === currentId} onClick={event => {
          const button = event.currentTarget.querySelector<HTMLButtonElement>(".rt-title");
          if (button) open(item.id, button);
        }}>
          <td className="rt-num">{index + 1}</td>
          <td><button type="button" className="rt-title" onClick={event => { event.stopPropagation(); open(item.id, event.currentTarget); }}>
            <Icon size={14} aria-label={label}/><span translate="no"><Highlight text={item.title} query={query}/></span>
            {item.scope === "restricted" && <LockKeyhole size={12} aria-label="受限"/>}
          </button></td>
          <td><Tag tone={KIND_TONE[item.kind]}>{label}</Tag></td>
          <td><OwnerTags item={item}/></td>
          <td>{item.origin === "core" ? null : <Tag tone="gray">{origins[item.origin]}</Tag>}</td>
          <td className="num"><time title={fullDate.format(item.updatedAt)}>{shortDate.format(item.updatedAt)}</time></td>
        </tr>;
      })}</tbody>
      <tfoot><tr><td colSpan={6}>共 <strong>{results.length}</strong> 条{pending ? ` · 待整理 ${pending} 条` : ""}</td></tr></tfoot>
    </table>
  </div>;
}

function MemoryBrowser({ onDeleted, controls, onBack, onSettings, revision, target, checkAccess }: {
  onDeleted(): void; controls: LibraryControls; onBack(): void; onSettings(): void; revision: number; target?: MemoryTarget; checkAccess(error: unknown): boolean;
}) {
  const [snapshot, setSnapshot] = useState<MemoryLibrarySnapshot>();
  const [attempt, setAttempt] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<Filter>(target?.pending ? "pending" : "all");
  const [selectedId, setSelectedId] = useState(target?.selectedId ?? "");
  const wide = useWideLibrary();
  const [viewChoice, setViewChoice] = useState<MemoryView>(() => { try { return localStorage.getItem(VIEW_KEY) === "table" ? "table" : "list"; } catch { return "list"; } });
  const view: MemoryView = wide ? viewChoice : "list";
  const chooseView = (next: MemoryView) => { setViewChoice(next); try { localStorage.setItem(VIEW_KEY, next); } catch { /* private mode */ } };
  const backButton = useRef<HTMLButtonElement>(null);
  const lastOpened = useRef<HTMLButtonElement>(null);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setLoading(true);
    setError("");
    void api<MemoryLibrarySnapshot>("memory/library", undefined, signal).then(value => {
      if (!signal.aborted) setSnapshot(value);
    }).catch((failure: unknown) => {
      if (signal.aborted || checkAccess(failure)) return;
      setSnapshot(undefined);
      setError(userErrorText(failure, "知识库读取失败"));
    }).finally(() => { if (!signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [revision, attempt, checkAccess]);

  const results = useMemo(() => searchMemories(snapshot?.items ?? [], filter, query), [snapshot, filter, query]);
  const order = useSortedRows(results, MEMORY_SORT);
  const visible = view === "table" ? order.sorted : results;
  const selected = results.find(({ item }) => item.id === selectedId);
  const current = selected ?? visible[0];
  const refresh = () => setAttempt(value => value + 1);
  const changeQuery = (value: string) => { setQuery(value); setSelectedId(""); };
  const reset = () => { changeQuery(""); setFilter("all"); input.current?.focus(); };
  const backLabel = target?.fromReply ? "返回对话" : target?.itemId ? "搜索结果" : target ? "返回书架" : "返回 NexBot";

  useLayoutEffect(() => {
    if (selectedId) backButton.current?.focus();
    else if (lastOpened.current) {
      lastOpened.current.focus({ preventScroll: true });
      lastOpened.current = null;
    }
  }, [selectedId]);
  const listed = !!target?.selectedId && !!snapshot;
  useLayoutEffect(() => {
    if (listed) document.querySelector('.library-item[aria-current="true"]')?.scrollIntoView?.({ block: "nearest" });
  }, [listed]);
  const detail = useRef<HTMLElement>(null);
  const detailReady = !!target?.itemId && !!snapshot;
  useLayoutEffect(() => {
    if (detailReady) detail.current?.querySelector("mark")?.scrollIntoView?.({ block: "center" });
  }, [detailReady]);
  useLibraryControls(controls, !target?.itemId, () => {
    if (selected && backButton.current?.offsetWidth) setSelectedId("");
    else if (query) changeQuery("");
    else return false;
    return true;
  }, () => input.current?.focus());

  if (target?.itemId) {
    const item = snapshot?.items.find(entry => entry.id === target.itemId);
    return <article className="library-page lib-single" ref={detail}>
      <button type="button" className="lib-link" onClick={onBack}><ArrowLeft size={17}/>{backLabel}</button>
      {item ? <MemoryPage item={item} showEvidence query={target.query}/> :
        <LibraryStatus error={error} retry={refresh} empty={!loading ? "记忆已失效" : undefined}/>}
    </article>;
  }
  return <div className="library-layout" data-reading={!!selected} data-view={view}>
    <div className="library-tools">
      <div className="library-title">
        <button type="button" className="icon-button" aria-label={backLabel} title={backLabel} onClick={onBack}><ArrowLeft size={18}/></button>
        <h1>{target ? "全部记忆" : "知识库"}</h1>
        {snapshot && <span role="status">{results.length} 条</span>}
        {wide && <span className="library-view"><SegmentedControl label="记忆视图" value={view} onChange={chooseView} options={[
          { value: "list", label: <List size={15} aria-hidden="true"/>, ariaLabel: "列表", title: "列表" },
          { value: "table", label: <Table2 size={15} aria-hidden="true"/>, ariaLabel: "表格", title: "表格" },
        ]}/></span>}
        <button type="button" className="icon-button library-refresh" aria-label="刷新知识库" title="刷新知识库" disabled={loading} onClick={refresh}><RefreshCw size={16}/></button>
        <button type="button" className="icon-button" aria-label="知识库设置" title="知识库设置" onClick={onSettings}><Settings size={17}/></button>
      </div>
      {snapshot && !snapshot.enabled && <button type="button" className="library-disabled" onClick={onSettings}>自动收集已关闭</button>}
      <div className="library-search">
        <Search size={16} aria-hidden="true"/>
        <input ref={input} value={query} placeholder="搜索记忆" autoComplete="off" aria-label="搜索记忆" onChange={event => changeQuery(event.target.value)} maxLength={200}/>
        {query && <button type="button" className="icon-button" aria-label="清空搜索" onClick={() => { changeQuery(""); input.current?.focus(); }}><X size={15}/></button>}
      </div>
      <div className="library-filters" role="group" aria-label="记忆类型">
        {(Object.keys(filters) as Filter[]).filter(key => key !== "pending" || target).map(key => <button key={key} type="button" aria-pressed={filter === key} onClick={() => {
          setFilter(key); setSelectedId("");
        }}>{filters[key]}</button>)}
      </div>
    </div>
    {view === "table" ? <MemoryTable order={order} results={results} currentId={current?.item.id} query={query}
      open={(id, from) => { lastOpened.current = from; setSelectedId(id); }}/> :
    <div className="library-list" key={`${filter}:${query}`} role="group" aria-label="记忆列表" aria-busy={loading}>
      {results.map(({ item, snippet }) => {
        const { label, icon: Icon } = types[item.kind];
        return <button type="button" key={item.id} className="library-item" aria-current={current.item.id === item.id ? "true" : undefined}
          onClick={event => { lastOpened.current = event.currentTarget; setSelectedId(item.id); }}>
          <span className="library-item-heading">
            <Icon size={15} aria-label={label}/><strong translate="no"><Highlight text={item.title} query={query}/></strong>
            {item.scope === "restricted" && <LockKeyhole size={13} aria-label="受限"/>}
            <time title={fullDate.format(item.updatedAt)}>{shortDate.format(item.updatedAt)}</time>
          </span>
          <span className="library-snippet" translate="no"><Highlight text={snippet} query={query}/></span>
        </button>;
      })}
    </div>}
    {current ? <article className="library-page" key={current.item.id} aria-label={current.item.title}>
      <button type="button" className="library-back" ref={backButton} onClick={() => setSelectedId("")}><ChevronLeft size={18}/>记忆列表</button>
      <MemoryPage item={current.item} showEvidence={current.showEvidence} query={query}
        onDeleted={snapshot?.canDeleteMemory ? () => {
          const index = visible.indexOf(current);
          setSelectedId(visible[index + 1]?.item.id ?? visible[index - 1]?.item.id ?? "");
          setSnapshot(value => value && { ...value, items: value.items.filter(item => item.id !== current.item.id) });
          onDeleted();
        } : undefined}/>
    </article> : <LibraryStatus error={error} retry={refresh} empty={loading ? undefined : snapshot?.items.length ? "没有匹配的记忆" : "还没有保存的记忆"}>
      {!!snapshot?.items.length && <button type="button" onClick={reset}>查看全部</button>}
    </LibraryStatus>}
  </div>;
}

function DeleteMemory({ id, onDeleted }: { id: string; onDeleted(): void }) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function remove() {
    setBusy(true);
    setError("");
    try {
      await postLibrary("delete-memory", { id });
      onDeleted();
    } catch (failure) {
      setError(userErrorText(failure, "删除失败"));
      setBusy(false);
    }
  }
  return <>
    <button className="library-delete" type="button" onClick={() => { setError(""); setOpen(true); }}>删除</button>
    <ConfirmDialog open={open} title="删除这条记忆？" description="助手不再使用这条内容。" confirmLabel="删除"
      onClose={() => setOpen(false)} onConfirm={remove} busy={busy} error={error}/>
  </>;
}

function MemoryPage({ item, showEvidence, query, onDeleted }: {
  item: MemoryLibraryItem; showEvidence: boolean; query?: string; onDeleted?: () => void;
}) {
  const { icon: Icon, label } = types[item.kind];
  return <div className="library-paper">
    <div className="library-type"><Icon size={16}/>{label}
      {onDeleted && (item.kind === "topic" || item.kind === "fact" || item.kind === "experience") &&
        <DeleteMemory id={item.id} onDeleted={onDeleted}/>}
    </div>
    <h2 translate="no"><Highlight text={item.title} query={query}/></h2>
    <div className="library-meta">
      {item.origin !== "core" && <span>{origins[item.origin]}</span>}
      <span>{item.scope === "restricted" && <LockKeyhole size={13}/>}{scopeText(item)}</span>
      <time>更新于 {fullDate.format(item.updatedAt)}</time>
    </div>
    <div className="library-text" translate="no"><Highlight text={item.content} query={query}/></div>
    {item.evidence.length > 0 && <details className="library-evidence" key={String(showEvidence)} open={showEvidence}>
      <summary>相关片段 <span>{item.evidence.length}</span></summary>
      {item.evidence.map((part, index) => <div key={index}>
        <div className="library-meta"><span>{origins[part.origin]}</span><span>{part.assistant}</span><time>{fullDate.format(part.updatedAt)}</time></div>
        <div className="library-text" translate="no"><Highlight text={part.content} query={query}/></div>
      </div>)}
    </details>}
  </div>;
}
