import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDownWideNarrow, ArrowLeft, BookOpen, Bot, Check, ChevronRight, History, Inbox, Layers, LayoutGrid,
  List, LockKeyhole, Menu, PanelLeftClose, PanelLeftOpen, Plus, RefreshCw, Search, Settings, SquareTerminal, Star, X,
} from "lucide-react";
import type { LibraryBookSummary, LibrarySearchHit, MemoryShelf } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { BrandMark } from "./components/BrandMark";
import { libraryCovers } from "./library-covers";
import {
  ChapterStar, fullDate, Highlight, LibraryStatus, postLibrary, shortDate, ThemeChoices, useLibraryControls,
  type LibraryControls, type LibrarySettings, type ReadingTarget, type UpdateReading,
} from "./library-ui";

interface Props {
  active: boolean;
  shelf: MemoryShelf;
  userName: string;
  controls: LibraryControls;
  settings: LibrarySettings;
  onExit(): void;
  onSettings(): void;
  refresh(): void;
  compose(enabled: boolean): Promise<void>;
  update: UpdateReading;
  checkAccess(error: unknown): boolean;
  open(target: ReadingTarget): void;
  browse(target: { itemId?: string; query?: string; pending?: boolean }): void;
}

const sections = { home: "我的书架", recent: "最近更新", saved: "我的收藏" };
const orderLabels = { default: "默认顺序", recent: "最近更新", chapters: "章节数", title: "书名" };
type Area = keyof typeof sections | { contributor: string };
type Order = keyof typeof orderLabels;

function Cover({ book }: { book: LibraryBookSummary }) {
  const length = [...book.title].reduce((size, letter) => size + (letter.charCodeAt(0) < 128 ? 0.57 : 1), 0);
  return <span className="lib-cover" data-cover={book.cover} aria-hidden="true">
    <img alt="" draggable="false" loading="lazy" src={libraryCovers[book.cover]}/>
    <span className="lib-cover-type" data-length={length > 12 ? "long" : length > 5 ? "medium" : "short"}>
      <strong translate="no">{book.title}</strong>
    </span>
    {book.chapters.some(chapter => chapter.unread) && <span className="lib-ribbon"/>}
  </span>;
}

function ShelfGrid({ books, open }: { books: LibraryBookSummary[]; open: Props["open"] }) {
  return <div className="lib-shelves" role="group" aria-label="我的书架">
    {books.map(book => <button type="button" className="lib-volume" title={book.title} key={book.id}
      onClick={() => open({ bookId: book.id })}>
      <Cover book={book}/><span className="sr-only" translate="no">{book.title}</span>
      <span className="lib-caption">
        {book.scope === "restricted" && <LockKeyhole size={12} aria-label="受限"/>}
        <span>{book.chapters.length} 章</span>
        {book.chapters.some(chapter => chapter.unread) && <span className="lib-fresh">有更新</span>}
      </span>
    </button>)}
  </div>;
}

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

export function LibraryShelf({ active, shelf, controls, userName, settings, onExit, onSettings, refresh, compose, update, checkAccess, open, browse }: Props) {
  const [area, setArea] = useState<Area>("home");
  const [order, setOrder] = useState<Order>("default");
  const [list, setList] = useState(false);
  const [collapsed, setCollapsed] = useState(false);
  const [menu, setMenu] = useState<"nav" | "sort" | "settings" | "create">();
  const [composing, setComposing] = useState(false);
  const [query, setQuery] = useState("");
  const [newTitle, setNewTitle] = useState("");
  const [newDesc, setNewDesc] = useState("");
  const [newContent, setNewContent] = useState("");
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState("");
  const input = useRef<HTMLInputElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const lastOpened = useRef<HTMLElement | null>(null);
  const menuButton = useRef<HTMLButtonElement>(null);
  const closeMenu = useRef<HTMLButtonElement>(null);
  const previousTop = useRef(0);
  const needle = query.trim();
  const { results, retry } = useSearch(needle, shelf.revision, active, checkAccess);
  const books = useMemo(() => {
    const sorted = shelf.books.filter(book => book.chapters.length);
    if (order === "recent") sorted.sort((a, b) => b.updatedAt - a.updatedAt);
    if (order === "chapters") sorted.sort((a, b) => b.chapters.length - a.chapters.length);
    if (order === "title") sorted.sort((a, b) => a.title.localeCompare(b.title));
    return sorted;
  }, [shelf.books, order]);
  const chapters = useMemo(() => books.flatMap(book => book.chapters.map(chapter => ({ book, chapter }))), [books]);
  const contributors = useMemo(() => {
    const counts = new Map<string, number>();
    for (const { chapter } of chapters) for (const name of new Set(chapter.contributors)) {
      if (name) counts.set(name, (counts.get(name) ?? 0) + 1);
    }
    return [...counts];
  }, [chapters]);
  const pending = shelf.pendingCount;
  const unread = chapters.filter(row => row.chapter.unread).length;
  const saved = chapters.filter(row => row.chapter.saved).length;
  const rows = useMemo(() => {
    const allowed = chapters.filter(({ chapter }) => {
      if (area === "saved") return chapter.saved;
      return typeof area === "string" || chapter.contributors.includes(area.contributor);
    });
    if (area === "recent") allowed.sort((a, b) => b.chapter.updatedAt - a.chapter.updatedAt);
    const hits = new Map(results?.hits.filter(hit => hit.chapterId).map(hit => [hit.chapterId, hit]));
    return allowed.flatMap(row => {
      const hit = hits.get(row.chapter.id);
      return needle && !hit ? [] : [{ ...row, hit }];
    });
  }, [area, chapters, needle, results]);
  const loose = needle && area === "home" ? results?.hits.filter(hit => hit.itemId) ?? [] : [];
  const grid = area === "home" && !list && !needle;
  const title = needle ? "搜索结果" : area === "home" ? "知识库" : typeof area === "string" ? sections[area] : area.contributor;
  const count = needle ? (results ? `${rows.length + loose.length} 条` : "") : area === "home" ? `${books.length} 本书 · ${chapters.length} 章` : `${rows.length} 章`;
  const switchArea = (value: Area) => {
    setArea(value);
    setQuery("");
    setList(false);
    setMenu(undefined);
  };
  const clear = () => { setQuery(""); input.current?.focus(); };
  const dismiss = () => {
    setMenu(undefined);
    if (menu === "nav") menuButton.current?.focus({ preventScroll: true });
  };
  useLibraryControls(controls, active, () => {
    if (menu) dismiss();
    else if (query) clear();
    else if (area !== "home" || list) switchArea("home");
    else return false;
    return true;
  }, () => { setMenu(undefined); input.current?.focus(); input.current?.select(); });
  useLayoutEffect(() => {
    if (viewport.current) viewport.current.scrollTop = 0;
    previousTop.current = 0;
  }, [query, area, list, order]);
  useLayoutEffect(() => {
    if (!active || !lastOpened.current || (needle && !results)) return;
    if (viewport.current) viewport.current.scrollTop = previousTop.current;
    lastOpened.current.focus({ preventScroll: true });
    lastOpened.current = null;
  }, [active, needle, results]);
  useLayoutEffect(() => {
    if (menu) closeMenu.current?.focus({ preventScroll: true });
    const parent = menuButton.current?.closest(".lib-shelf");
    if (menu !== "nav" || !parent) return;
    const observer = new ResizeObserver(([entry]) => { if (entry.contentRect.width >= 850) setMenu(undefined); });
    observer.observe(parent);
    return () => observer.disconnect();
  }, [menu]);
  const remember = (button: HTMLElement) => {
    lastOpened.current = button;
    previousTop.current = viewport.current?.scrollTop ?? 0;
  };
  const chooseArea = (value: Area, label: string, Icon: typeof BookOpen, badge?: string) => {
    const contributor = typeof value !== "string";
    const selected = contributor ? typeof area !== "string" && area.contributor === value.contributor : area === value;
    return <button type="button" key={`${contributor}:${label}`} aria-label={label} title={label} aria-current={selected ? "page" : undefined}
      className={contributor ? "lib-contributor" : undefined} onClick={() => switchArea(value)}>
      {contributor ? <i><Icon size={15}/></i> : <Icon size={19}/>}
      <span translate={contributor ? "no" : undefined}>{label}</span>{badge && <small>{badge}</small>}
    </button>;
  };
  const memoryLinks = <div className="lib-memory-links">
    <button type="button" onClick={event => { remember(event.currentTarget); browse({}); }}><Layers size={16}/>全部记忆<ChevronRight size={14}/></button>
    {pending > 0 && <button type="button" onClick={event => { remember(event.currentTarget); browse({ pending: true }); }}><Inbox size={16}/>待整理 <small>{pending}</small><ChevronRight size={14}/></button>}
  </div>;

  return <div className="lib-shelf" hidden={!active} data-collapsed={collapsed} data-menu={menu}>
    {menu === "nav" && <button type="button" className="lib-veil" aria-label="关闭侧栏" onClick={dismiss}/>}
    <aside className="lib-rail" aria-label="知识库导航" inert={menu === "settings" || menu === "sort"}>
      <div className="lib-brand">
        <button type="button" title="返回 NexBot" aria-label="返回 NexBot" onClick={onExit}><ArrowLeft size={16}/><BrandMark size={34}/><strong>NexBot</strong></button>
        <button className="lib-icon lib-collapse" type="button" aria-label={collapsed ? "展开侧栏" : "收起侧栏"}
          aria-expanded={!collapsed} onClick={() => setCollapsed(value => !value)}>{collapsed ? <PanelLeftOpen size={18}/> : <PanelLeftClose size={18}/>}</button>
        <button className="lib-icon lib-mobile" type="button" ref={menu === "nav" ? closeMenu : undefined} aria-label="收起侧栏" onClick={dismiss}><X size={18}/></button>
      </div>
      <nav aria-label="我的知识库">
        {chooseArea("home", sections.home, BookOpen)}
        {chooseArea("recent", sections.recent, History, unread ? `+${unread}` : undefined)}
        {chooseArea("saved", sections.saved, Star, String(saved))}
      </nav>
      {contributors.length > 0 && <><h2>记忆来源</h2><nav className="lib-contributors" aria-label="按来源查看">
        {contributors.map(([name, amount]) => chooseArea({ contributor: name }, name, name === "NexAgent" ? SquareTerminal : Bot, String(amount)))}
      </nav></>}
      <div className="lib-account">
        <span className="lib-avatar" aria-hidden="true">{[...userName][0]}</span><strong translate="no">{userName}</strong>
        <button type="button" className="lib-icon" aria-label="刷新知识库" title="刷新知识库" onClick={refresh}><RefreshCw size={16}/></button>
        <button type="button" className="lib-icon" aria-label="知识库设置" title="知识库设置" onClick={() => setMenu("settings")}><Settings size={17}/></button>
      </div>
    </aside>
    <div className="lib-collection" inert={menu === "nav" || menu === "settings"}>
      {menu === "sort" && <button type="button" className="lib-veil" aria-label="关闭排序" onClick={dismiss}/>}
      <header className="lib-topbar">
        <button type="button" className="lib-icon lib-mobile" ref={menuButton} aria-expanded={menu === "nav"} aria-label="打开侧栏" onClick={() => setMenu("nav")}><Menu size={19}/></button>
        <div className="lib-heading"><h1 title={title}>{title}</h1><span role="status">{count}</span></div>
        <div className="lib-search">
          <Search size={16}/>
          <input ref={input} value={query} placeholder="搜索知识或记忆" aria-label="搜索知识或记忆" autoComplete="off" spellCheck={false}
            maxLength={100} onChange={event => setQuery(event.target.value)} onKeyDown={event => {
              if (event.key === "Enter" && !event.nativeEvent.isComposing && needle) viewport.current?.querySelector<HTMLButtonElement>(".lib-result-open")?.click();
            }}/>
          {query ? <button type="button" className="lib-icon" aria-label="清空搜索" onClick={clear}><X size={15}/></button> : <kbd>/</kbd>}
        </div>
        <button type="button" className="lib-icon" aria-label="新建知识库" title="新建知识库" onClick={() => {
          setNewTitle(""); setNewDesc(""); setNewContent(""); setCreateError(""); setMenu("create");
        }}><Plus size={18}/></button>
        {area === "home" && !needle && books.length > 0 && <>
          <div className="lib-sort">
            <button type="button" className="lib-icon" aria-label="排序" title="排序" aria-expanded={menu === "sort"} onClick={() => setMenu(menu === "sort" ? undefined : "sort")}><ArrowDownWideNarrow size={18}/></button>
            {menu === "sort" && <div className="lib-sort-choices" role="group" aria-label="排序">
              {(Object.keys(orderLabels) as Order[]).map(key => <button key={key} type="button" aria-pressed={order === key}
                ref={order === key ? closeMenu : undefined} onClick={() => { setOrder(key); dismiss(); }}>{orderLabels[key]}{key === order && <Check size={15}/>}</button>)}
            </div>}
          </div>
          <div className="lib-switch" role="group" aria-label="视图切换">
            <button type="button" title="书架视图" aria-label="书架视图" aria-pressed={!list} onClick={() => setList(false)}><LayoutGrid size={17}/></button>
            <button type="button" title="列表视图" aria-label="列表视图" aria-pressed={list} onClick={() => setList(true)}><List size={18}/></button>
          </div>
        </>}
      </header>
      {!shelf.enabled && <button className="lib-disabled" type="button" onClick={onSettings}>长期记忆已关闭<ChevronRight size={14}/></button>}
      <div className="lib-viewport" ref={viewport} onClickCapture={event => {
        const button = (event.target as Element).closest<HTMLElement>(".lib-volume,.lib-result-open");
        if (button) remember(button);
      }}>
        <div className="lib-content">
          {grid && books.length ? <ShelfGrid books={books} open={open}/> : <div className="lib-results">
            {area === "home" && !needle && memoryLinks}
            {needle && (!results || results.error) ? <LibraryStatus error={results?.error} retry={retry}/> :
              !rows.length && !loose.length ? <LibraryStatus empty={needle ? "没有匹配的记忆" : area === "saved" ? "还没有收藏的章节" : pending ? "还没有成书的记忆" : "还没有保存的记忆"}>
                {needle ? <button type="button" onClick={clear}>清空搜索</button> : area !== "home" && <button type="button" onClick={() => switchArea("home")}>回到书架</button>}
              </LibraryStatus> : <>
                {rows.map(({ book, chapter, hit }) => <div className="lib-result" key={chapter.id}>
                  <button type="button" className="lib-result-open" onClick={() => open({
                    bookId: book.id, chapterId: chapter.id, blockId: hit?.blockId, sourceId: hit?.sourceId, query: needle,
                    preferChange: !hit && area === "recent" && chapter.unread,
                  })}>
                    <Cover book={book}/>
                    <span className="lib-result-body">
                      <span className="lib-result-origin">
                        {book.scope === "restricted" && <LockKeyhole size={13} aria-label="受限"/>}
                        <span translate="no"><Highlight text={book.title} query={needle}/></span>{chapter.unread && <small>有更新</small>}
                      </span>
                      <strong translate="no"><Highlight text={chapter.title} query={needle}/></strong>
                      {hit ? <span className="lib-excerpt">{hit.sourceId && "来源："}<span translate="no"><Highlight text={hit.snippet} query={needle}/></span></span>
                        : !!chapter.contributors.length && <span className="lib-excerpt" translate="no">{chapter.contributors.join(" · ")}</span>}
                    </span>
                  </button>
                  <time title={fullDate.format(chapter.updatedAt)}>{shortDate.format(chapter.updatedAt)}</time>
                  <ChapterStar bookId={book.id} chapter={chapter} update={update}/>
                </div>)}
                {loose.map(hit => <div key={hit.itemId} className="lib-result">
                  <button type="button" className="lib-result-open" onClick={() => browse({ itemId: hit.itemId, query: needle })}>
                    <span className="lib-loose"><Layers size={20}/></span>
                    <span className="lib-result-body"><span className="lib-result-origin">记忆</span>
                      <strong translate="no"><Highlight text={hit.title} query={needle}/></strong>
                      <span className="lib-excerpt" translate="no"><Highlight text={hit.snippet} query={needle}/></span>
                    </span>
                  </button>
                </div>)}
              </>}
          </div>}
        </div>
      </div>
    </div>
    {menu === "settings" && <>
      <button type="button" className="lib-veil" aria-label="关闭知识库设置" onClick={dismiss}/>
      <section className="lib-settings" aria-label="知识库设置" role="dialog" aria-modal="true">
        <div className="lib-panel-heading"><h2>知识库设置</h2><button ref={closeMenu} type="button" className="lib-icon" aria-label="关闭" onClick={dismiss}><X size={18}/></button></div>
        <ThemeChoices {...settings}/>
        <label className="lib-preference">后台整理章节（额外调用记忆模型）
          <input type="checkbox" checked={shelf.composeEnabled} disabled={composing || (!shelf.enabled && !shelf.composeEnabled)}
            onChange={event => { setComposing(true); void compose(event.target.checked).finally(() => setComposing(false)); }}/>
        </label>
        <button type="button" className="lib-link" onClick={onSettings}>长期记忆设置<ChevronRight size={14}/></button>
      </section>
    </>}
    {menu === "create" && <>
      <button type="button" className="lib-veil lib-shaded" aria-label="关闭新建知识库" onClick={dismiss}/>
      <section className="lib-editor-modal" role="dialog" aria-modal="true" aria-label="新建知识库">
        <div className="lib-panel-heading"><h2>新建知识库</h2><button className="lib-icon" type="button" aria-label="关闭" onClick={dismiss} ref={closeMenu}><X size={18}/></button></div>
        <div className="lib-editor-body">
          <label className="lib-field"><span>书名</span><input value={newTitle} maxLength={200} placeholder="例如：前端规范" onChange={e => setNewTitle(e.target.value)}/></label>
          <label className="lib-field"><span>简介（可选）</span><input value={newDesc} maxLength={500} onChange={e => setNewDesc(e.target.value)}/></label>
          <label className="lib-field"><span>索引页正文（Markdown）</span><textarea rows={10} value={newContent} placeholder="可先写总览并用 [[专题页]] 建立互链" onChange={e => setNewContent(e.target.value)}/></label>
          {createError && <p className="lib-editor-error" role="alert">{createError}</p>}
        </div>
        <div className="lib-editor-actions">
          <div className="lib-editor-spacer"/>
          <button type="button" disabled={creating} onClick={dismiss}>取消</button>
          <button type="button" className="lib-primary" disabled={creating} onClick={() => {
            if (!newTitle.trim()) { setCreateError("请填写书名"); return; }
            setCreating(true); setCreateError("");
            void postLibrary("create-book", {
              title: newTitle.trim(),
              ...(newDesc.trim() ? { description: newDesc.trim() } : {}),
              indexContent: newContent.trim() || `# ${newTitle.trim()}\n\n待补充索引与专题页。`,
            }).then(res => {
              dismiss();
              refresh();
              open({ bookId: res.bookId, ...(res.warnings[0] ? { notice: res.warnings[0] } : {}) });
            }).catch((error: unknown) => {
              if (!checkAccess(error)) setCreateError(userErrorText(error, "创建失败"));
            }).finally(() => setCreating(false));
          }}>{creating ? "创建中…" : "创建"}</button>
        </div>
      </section>
    </>}
  </div>;
}
