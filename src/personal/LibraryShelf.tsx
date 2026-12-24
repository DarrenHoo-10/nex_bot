import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ArrowLeft, ChevronLeft, ChevronRight, FileText, Plus, Search, Star, X } from "lucide-react";
import type { LibraryBookSummary, LibrarySearchHit, MemoryEntry, MemoryFeed, MemoryShelf } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { SidebarToggleIcon } from "./components/SidebarToggleIcon";
import { BrandMark } from "./components/BrandMark";
import { ReminderDialog } from "./KnowledgeReminders";
import { FeltLibraryMark } from "./components/FeltLibraryMark";
import { AgentAvatar } from "./components/AgentAvatar";
import { LibraryStatus, postLibrary, useLibraryControls, type LibraryControls, type ReadingTarget } from "./library-ui";
import type { MemoryActions } from "./MemoryActions";
import { EmptyLibrary, LibraryRow, MemoryList, MemoryRow, Restricted } from "./MemoryList";

interface Props {
  active: boolean;
  shelf: MemoryShelf;
  feed: MemoryFeed;
  actions: MemoryActions;
  controls: LibraryControls;
  account(compact: boolean): ReactNode;
  onExit(): void;
  onSettings(): void;
  create(): void;
  checkAccess(error: unknown): boolean;
  open(target: ReadingTarget): void;
  browse(id?: string): void;
  children?: ReactNode;
  initialDocuments: boolean;
}

function Documents({ books, open, create }: Pick<Props, "open" | "create"> & { books: LibraryBookSummary[] }) {
  if (!books.length) return <EmptyLibrary text="还没有资料" create={create}/>;
  const volumes = books.filter(book => book.chapters.length > 1);
  const singles = books.filter(book => book.chapters.length === 1);
  return <>
    {!!volumes.length && <div className="lib-shelves">
      {volumes.map(book => <button type="button" className="lib-tile lib-volume" title={book.title} key={book.id}
        onClick={() => open({ bookId: book.id })}>
        <FeltLibraryMark cover={book.cover} size={96}/>
        <strong translate="no">{book.title}{book.scope === "restricted" && <Restricted/>}</strong>
        <small>{book.chapters.length} 页</small>
      </button>)}
    </div>}
    {!!volumes.length && !!singles.length && <h2>单篇</h2>}
    {singles.map(book => <LibraryRow key={book.id} title={book.title} snippet={book.preview} at={book.updatedAt}
      restricted={book.scope === "restricted"} open={() => open({ bookId: book.id })}/>)}
  </>;
}

const sections = { memories: "记忆", documents: "资料", saved: "收藏" };
type Area = keyof typeof sections;

function useSearch(query: string, revision: string, active: boolean, checkAccess: Props["checkAccess"]) {
  const [results, setResults] = useState<{ key: string; hits: LibrarySearchHit[]; error?: string }>();
  const [attempt, setAttempt] = useState(0);
  const key = JSON.stringify([revision, query, attempt]);
  const current = results?.key === key ? results : undefined;
  useEffect(() => {
    if (!query || !active || current) return;
    const controller = new AbortController();
    const { signal } = controller;
    const timer = setTimeout(() => {
      void postLibrary("search", { query }, signal).then(({ hits }) => {
        if (!signal.aborted) setResults({ key, hits });
      }).catch((error: unknown) => {
        if (!signal.aborted && !checkAccess(error)) setResults({ key, hits: [], error: userErrorText(error, "搜索失败") });
      });
    }, 240);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [query, current, active, key, checkAccess]);
  return { results: current, retry: () => setAttempt(value => value + 1) };
}

function searchRows(hits: LibrarySearchHit[], items: MemoryEntry[], books: LibraryBookSummary[]) {
  if (!hits.length) return { memories: [], pages: [] };
  const byId = new Map(items.map(item => [item.id, item]));
  const documents = new Map(books.map(book => [book.id, book]));
  const memories: { item: MemoryEntry; hit: LibrarySearchHit }[] = [];
  const pages: { book: LibraryBookSummary; hit: LibrarySearchHit }[] = [];
  for (const hit of hits) {
    if (hit.memoryId) {
      const item = byId.get(hit.memoryId);
      if (item) memories.push({ item, hit });
      byId.delete(hit.memoryId);
    } else {
      const book = hit.bookId ? documents.get(hit.bookId) : books.find(b => b.chapters.some(c =>
        (hit.chapterId && c.id === hit.chapterId) || (c.documentId && hit.itemId === `document:${c.documentId}`)));
      if (book) pages.push({ book, hit });
    }
  }
  return { memories, pages };
}

export function LibraryShelf({ active, shelf, feed, actions, controls, account, onExit, onSettings,
  create, checkAccess, open, browse, children, initialDocuments }: Props) {
  const [area, setArea] = useState<Area>(initialDocuments ? "documents" : "memories");
  const [filter, select] = useState<string>();
  const [collapsed, setCollapsed] = useState(false);
  const [reminders, setReminders] = useState(false);
  const [query, setQuery] = useState("");
  const input = useRef<HTMLInputElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const lastOpened = useRef<HTMLElement>(null);
  const needle = query.trim();
  const home = active && !children;
  const { results, retry } = useSearch(needle, JSON.stringify([shelf.revision, feed.revision]), home, checkAccess);
  const books = useMemo(() => shelf.books.filter(book => book.kind === "document" && book.chapters.length), [shelf.books]);
  const saved = useMemo(() => [
    ...feed.items.filter(item => item.saved).map(item => ({ item, at: item.updatedAt })),
    ...books.flatMap(book => book.chapters.filter(c => c.saved).map(chapter => ({ book, chapter, at: chapter.updatedAt }))),
  ].sort((a, b) => b.at - a.at), [feed.items, books]);
  const projects = new Map(feed.projects.map(p => [p.key, p]));
  const selected = filter ? projects.get(filter) : undefined;
  useEffect(() => {
    if (filter && !selected) select(undefined);
  }, [filter, selected]);
  const { memories, pages } = useMemo(() => searchRows(results?.hits ?? [], feed.items, shelf.books), [results, feed.items, shelf.books]);
  const counts = { memories: feed.items.length, documents: books.length, saved: saved.length };
  const count = needle ? (results ? `${memories.length + pages.length} 条` : "") :
    area === "documents" ? (books.length ? `${books.length} 份` : "") : `${counts[area]} 条`;
  const addingBook = area === "documents" && !needle;
  const addLabel = addingBook ? "新建" : "记一条";
  const switchArea = (value: Area) => {
    lastOpened.current = null;
    if (children) browse();
    setArea(value);
    setQuery("");
    if (viewport.current) viewport.current.scrollTop = 0;
  };
  const clear = () => { setQuery(""); input.current?.focus(); };
  useLibraryControls(controls, home, () => {
    if (reminders) setReminders(false);
    else if (query) clear();
    else if (area !== "memories") switchArea("memories");
    else if (selected) select(undefined);
    else return false;
    return true;
  }, () => { input.current?.focus(); input.current?.select(); });
  useLayoutEffect(() => {
    if (viewport.current) viewport.current.scrollTop = 0;
    if (!needle && area === "memories" && selected) {
      viewport.current?.querySelector(".lib-projects [aria-pressed=true]")?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    }
  }, [query, area, needle, selected?.key]);
  useLayoutEffect(() => {
    if (!home || (needle && !results)) return;
    const last = lastOpened.current;
    if (last?.isConnected) last.focus({ preventScroll: true });
    else if (!document.activeElement || document.activeElement === document.body) viewport.current?.focus({ preventScroll: true });
    lastOpened.current = null;
  }, [home, needle, results, feed.items]);
  const renderMemory = (item: MemoryEntry, snippet?: string) => <MemoryRow key={item.id} item={item} actions={actions}
    open={browse} project={projects.get(item.project)} query={needle} snippet={snippet}/>;
  const nav = (mobile = false) => <nav className={mobile ? "lib-tabs" : undefined} aria-label="我的知识库">
    {(Object.keys(sections) as Area[]).map(value => <button key={value} type="button" title={sections[value]} aria-label={sections[value]}
      aria-current={(children ? "memories" : area) === value ? "page" : undefined} onClick={() => switchArea(value)}>
      {!mobile && (value === "memories" ? <FeltLibraryMark size={24}/> : value === "documents" ? <FileText size={19}/> : <Star size={19}/>)}
      <span>{sections[value]}</span>{!mobile && <small>{counts[value]}</small>}
    </button>)}
  </nav>;
  return <div className="lib-shelf" hidden={!active} data-collapsed={collapsed}>
    <aside className="lib-rail" aria-label="知识库导航">
      <div className="lib-brand">
        <button type="button" title="返回 NexBot" aria-label="返回 NexBot" onClick={onExit}><ArrowLeft size={16}/><BrandMark size={32}/><strong>NexBot</strong></button>
        <button className="lib-icon lib-collapse" type="button" aria-label={collapsed ? "展开侧栏" : "收起侧栏"}
          aria-expanded={!collapsed} onClick={() => setCollapsed(value => !value)}><SidebarToggleIcon direction={collapsed ? "expand" : "collapse"} size={18}/></button>
      </div>
      {nav()}
      <div className="lib-account">{account(collapsed)}</div>
    </aside>
    <div className="lib-viewport" ref={viewport} tabIndex={-1} hidden={!!children} onClickCapture={event => {
      const button = (event.target as Element).closest<HTMLElement>('.lib-volume,.lib-result-open,.lib-empty button,.lib-add[aria-label="新建"]');
      if (button) lastOpened.current = button;
    }}>
      <div className="lib-content">
        <header className="lib-topbar">
          <button type="button" className="lib-icon lib-mobile" aria-label="返回 NexBot" onClick={onExit}><ChevronLeft size={21}/></button>
          <h1>{needle ? "搜索" : sections[area]}</h1><span role="status">{count}</span>
          <div className="lib-search-row">
            <div className="lib-search">
              <Search size={16}/>
              <input ref={input} value={query} placeholder="搜索" aria-label="搜索" autoComplete="off" spellCheck={false}
                maxLength={100} onChange={event => setQuery(event.target.value)} onKeyDown={event => {
                  if (event.key === "Enter" && !event.nativeEvent.isComposing && needle) viewport.current?.querySelector<HTMLButtonElement>(".lib-result-open")?.click();
                }}/>
              {query && <button type="button" className="lib-icon" aria-label="清空搜索" onClick={clear}><X size={15}/></button>}
            </div>
            {shelf.remindersAvailable && <button type="button" className="lib-reminders" aria-haspopup="dialog"
              aria-label="回顾与提醒" onClick={() => setReminders(true)}><AgentAvatar appearance={{ kind: "plush", id: "apricot" }} size={24} showBadge={false}/>提醒</button>}
          </div>
          <button type="button" className="lib-icon lib-add" aria-label={addLabel} title={addLabel} disabled={actions.busy}
            onClick={addingBook ? create : () => actions.add(area === "memories" ? selected : undefined)}><Plus size={20}/></button>
        </header>
        {!feed.enabled && <button className="lib-disabled" type="button" onClick={onSettings}>自动收集已关闭<ChevronRight size={14}/></button>}
        {needle ? (!results || results.error ? <LibraryStatus error={results?.error} retry={retry}/> : <>
          {!!memories.length && <section><h2>记忆</h2>{memories.map(({ item, hit }) => renderMemory(item, hit.snippet))}</section>}
          {!!pages.length && <section><h2>资料</h2>{pages.map(({ book, hit }, i) => <LibraryRow key={i} title={hit.title} snippet={hit.snippet}
            query={needle} at={book.updatedAt} restricted={book.scope === "restricted"} name={hit.title.includes(book.title) ? undefined : book.title}
            open={() => open({ bookId: book.id, chapterId: hit.chapterId, blockId: hit.blockId, sourceId: hit.sourceId, query: needle })}/>)}</section>}
          {!memories.length && !pages.length && <EmptyLibrary text="没有找到"/>}
        </>) : area === "memories" ? <MemoryList feed={feed} selected={selected} select={select} actions={actions} open={browse}/> :
          area === "documents" ? <Documents books={books} open={open} create={create}/> :
          !saved.length ? <EmptyLibrary text="还没有收藏"/> : saved.map(row => "item" in row ? renderMemory(row.item) :
            <LibraryRow key={row.chapter.id} title={row.chapter.isIndex ? "总览" : row.chapter.title} name={row.book.title}
              snippet={row.chapter.summary || (row.book.chapters.length === 1 ? row.book.preview : undefined)}
              at={row.at} restricted={row.book.scope === "restricted"} open={() => open({ bookId: row.book.id, chapterId: row.chapter.id })}/>)}
      </div>
    </div>
    {children && <div className="lib-viewport">{children}</div>}
    {home && nav(true)}
    {reminders && home && shelf.remindersAvailable && <ReminderDialog onClose={() => setReminders(false)} onSettings={onSettings}/>}
  </div>;
}
