import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { ArrowLeft, ChevronLeft, FileText, Layers, LockKeyhole, MessageSquare, RefreshCw, Search, Settings, UserRound, X } from "lucide-react";
import type { LibraryBook, LibraryReadingUpdate, MemoryLibraryItem, MemoryLibrarySnapshot, MemoryShelf } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { LibraryReader } from "./LibraryReader";
import { LibraryShelf } from "./LibraryShelf";
import {
  fullDate, Highlight, LibraryStatus, origins, postLibrary, shortDate, statusOf, useLibraryControls, useLibrarySettings,
  type LibraryControls, type ReadingTarget,
} from "./library-ui";

interface Props {
  backRef: RefObject<(() => boolean) | undefined>;
  userName: string;
  blocked: boolean;
  onExit(): void;
  onSettings(): void;
}
interface MemoryTarget { pending?: boolean; itemId?: string; query?: string }

// The entire tree is keyed by workspace, boot and privacy epoch in AgentDesktop.
export function MemoryLibrary({ backRef, userName, blocked, onExit, onSettings }: Props) {
  const [shelf, setShelf] = useState<MemoryShelf | null>(); // null: pre-shelf Core
  const [failure, setFailure] = useState("");
  const [notice, setNotice] = useState("");
  const [refreshId, setRefreshId] = useState(0);
  const [stack, setStack] = useState<ReadingTarget[]>([]);
  const [memories, setMemories] = useState<MemoryTarget>();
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
    document.addEventListener("visibilitychange", foreground);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("focus", foreground);
      document.removeEventListener("visibilitychange", foreground);
    };
  }, [refresh]);

  const watchShelf = !!shelf && !memories;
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
      setStack(entries => entries.filter(entry => value.books.some(book => book.id === entry.bookId)));
    }).catch((error: unknown) => {
      if (signal.aborted) return;
      if (statusOf(error) === 404) {
        setStack([]);
        setMemories(undefined);
        setShelf(null);
      } else fail(error);
    });
    return () => controller.abort();
  }, [refreshId, fail, checkAccess]);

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

  const compose = async (composeEnabled: boolean) => {
    const { signal } = writes.current;
    try {
      await postLibrary("options", { composeEnabled }, signal);
      if (!signal.aborted) setShelf(value => value && { ...value, composeEnabled });
    } catch (error) {
      if (!signal.aborted && !checkAccess(error)) setNotice(userErrorText(error, "设置保存失败"));
    }
  };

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
  const back = () => {
    if (controls.current?.back()) return true;
    if (target) setStack(current => current.slice(0, -1));
    else if (memories) setMemories(undefined);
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
      if (event.defaultPrevented || event.isComposing || event.altKey) return;
      if (event.key === "Escape") {
        event.preventDefault();
        if (!back()) onExit();
        return;
      }
      const isFind = (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f";
      const slash = event.key === "/" && !event.ctrlKey && !event.metaKey && !(event.target instanceof HTMLInputElement);
      if ((isFind || slash) && controls.current) {
        event.preventDefault();
        controls.current.find();
      }
    };
    window.addEventListener("keydown", keyDown);
    return () => window.removeEventListener("keydown", keyDown);
  });

  return <section className="memory-library" aria-label="知识库" inert={blocked} data-library-dark={prefs.dark}>
    {shelf === undefined ? <div className="lib-gate">
      <button className="lib-link" type="button" onClick={onExit}><ArrowLeft size={17}/>返回 NexBot</button>
      <LibraryStatus error={failure} retry={refresh}/>
    </div> : <>
      {shelf && <LibraryShelf active={!target && !memories} shelf={shelf} userName={userName} controls={controls} settings={prefs}
        onExit={onExit} onSettings={onSettings} refresh={refresh} compose={compose} update={update} checkAccess={checkAccess}
        open={entry => setStack([entry])} browse={setMemories}/>}
      {(shelf === null || memories) && <MemoryBrowser key={shelf === null ? "legacy" : "all"} revision={refreshId} controls={controls}
        target={memories} onSettings={onSettings} onBack={shelf === null ? onExit : () => setMemories(undefined)} checkAccess={checkAccess}/>}
      {target && summary && <LibraryReader key={`${stack.length}:${target.bookId}`} target={target} summary={summary} blocked={blocked}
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
    const text = bodyMatch >= 0 ? item.content : evidence ? evidence.content : item.preview ?? item.content;
    const offset = needle ? Math.max(0, text.toLowerCase().indexOf(needle) - 22) : 0;
    const snippet = offset > 0 ? `…${text.slice(offset)}` : text;
    return [{ item, snippet: snippet.slice(0, 190), showEvidence: !!evidence }];
  });
}

function MemoryBrowser({ controls, onBack, onSettings, revision, target, checkAccess }: {
  controls: LibraryControls; onBack(): void; onSettings(): void; revision: number; target?: MemoryTarget; checkAccess(error: unknown): boolean;
}) {
  const [snapshot, setSnapshot] = useState<MemoryLibrarySnapshot>();
  const [attempt, setAttempt] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<Filter>(target?.pending ? "pending" : "all");
  const [selectedId, setSelectedId] = useState("");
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
  const selected = results.find(({ item }) => item.id === selectedId);
  const current = selected ?? results[0];
  const refresh = () => setAttempt(value => value + 1);
  const changeQuery = (value: string) => { setQuery(value); setSelectedId(""); };
  const reset = () => { changeQuery(""); setFilter("all"); input.current?.focus(); };
  const backLabel = target?.itemId ? "搜索结果" : target ? "返回书架" : "返回 NexBot";

  useLayoutEffect(() => {
    if (selectedId) backButton.current?.focus();
    else if (lastOpened.current) {
      lastOpened.current.focus({ preventScroll: true });
      lastOpened.current = null;
    }
  }, [selectedId]);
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
  return <div className="library-layout" data-reading={!!selected}>
    <div className="library-tools">
      <div className="library-title">
        <button type="button" className="icon-button" aria-label={backLabel} title={backLabel} onClick={onBack}><ArrowLeft size={18}/></button>
        <h1>{target ? "全部记忆" : "知识库"}</h1>
        {snapshot && <span role="status">{results.length} 条</span>}
        <button type="button" className="icon-button library-refresh" aria-label="刷新知识库" title="刷新知识库" disabled={loading} onClick={refresh}><RefreshCw size={16}/></button>
        <button type="button" className="icon-button" aria-label="长期记忆设置" title="长期记忆设置" onClick={onSettings}><Settings size={17}/></button>
      </div>
      {snapshot && !snapshot.enabled && <button type="button" className="library-disabled" onClick={onSettings}>长期记忆已关闭</button>}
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
    </div>
    {current ? <article className="library-page" key={current.item.id} aria-label={current.item.title}>
      <button type="button" className="library-back" ref={backButton} onClick={() => setSelectedId("")}><ChevronLeft size={18}/>记忆列表</button>
      <MemoryPage item={current.item} showEvidence={current.showEvidence} query={query}/>
    </article> : <LibraryStatus error={error} retry={refresh} empty={loading ? undefined : snapshot?.items.length ? "没有匹配的记忆" : "还没有保存的记忆"}>
      {!!snapshot?.items.length && <button type="button" onClick={reset}>查看全部</button>}
    </LibraryStatus>}
  </div>;
}

function MemoryPage({ item, showEvidence, query }: { item: MemoryLibraryItem; showEvidence: boolean; query?: string }) {
  const { icon: Icon, label } = types[item.kind];
  return <div className="library-paper">
    <div className="library-type"><Icon size={16}/>{label}</div>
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
