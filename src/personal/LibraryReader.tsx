import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft, ChevronDown, ChevronUp, Expand, FileText, PanelLeft, PanelLeftClose, Quote, Search, Shrink, X,
} from "lucide-react";
import type { LibraryBook, LibraryBookSummary, LibrarySource } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { bookOutline, renderDocument, sourceCount } from "./LibraryDocument";
import { useReading } from "./library-reading";
import {
  fullDate, Highlight, LibraryStatus, origins, postLibrary, statusOf, ThemeChoices, useLibraryControls,
  type LibraryControls, type LibrarySettings, type ReadingTarget, type UpdateReading,
} from "./library-ui";

interface ReaderProps {
  target: ReadingTarget;
  summary: LibraryBookSummary;
  controls: LibraryControls;
  settings: LibrarySettings;
  update: UpdateReading;
  blocked: boolean;
  backLabel: string;
  close(): void;
  related(restore: NonNullable<ReadingTarget["restore"]>, next: ReadingTarget): void;
  opened(book: LibraryBook, expectedRevision: string): void;
  checkAccess(error: unknown): boolean;
  refresh(): void;
}

export function LibraryReader(props: ReaderProps) {
  const { summary, target, opened, refresh, checkAccess } = props;
  const [book, setBook] = useState<LibraryBook>();
  const [failure, setFailure] = useState("");
  const [request, setRequest] = useState({ expected: summary.revision, target });
  const reload = (restore?: ReadingTarget["restore"]) => {
    setBook(undefined);
    setFailure("");
    setRequest({ expected: summary.revision, target: restore ? { bookId: target.bookId, restore } : request.target });
  };
  const stale = useCallback(() => {
    setBook(undefined);
    setFailure("文档有更新，请重新打开");
    refresh();
  }, [refresh]);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    void api<LibraryBook>(`memory/library/book?bookId=${encodeURIComponent(request.target.bookId)}`, undefined, signal)
      .then(value => {
        if (signal.aborted) return;
        setBook(value);
        opened(value, request.expected);
      }).catch((error: unknown) => {
        if (signal.aborted || checkAccess(error)) return;
        if (statusOf(error) === 404 || statusOf(error) === 409) stale();
        else setFailure(userErrorText(error, "文档读取失败"));
      });
    return () => controller.abort();
  }, [request, opened, checkAccess, stale]);
  const withdrawn = book && (book.scope !== summary.scope || (book.revision !== summary.revision &&
    book.chapters.some(c => !summary.chapters.some(next => next.id === c.id))));
  if (!book || withdrawn) return <div className="lib-gate">
    <button className="lib-link" type="button" onClick={props.close}><ArrowLeft size={17}/>{props.backLabel}</button>
    <LibraryStatus error={withdrawn ? "文档已变化" : failure} retry={() => reload()}/>
  </div>;
  return <ReaderView {...props} book={book} target={request.target} reload={reload} stale={stale}/>;
}

type Panel = "sources" | "find" | "options" | "outline";
function ReaderView({ book, target, controls, blocked, update, settings, backLabel, close, related, reload, summary, checkAccess, stale }: ReaderProps & {
  book: LibraryBook; reload(restore: ReadingTarget["restore"]): void; stale(): void;
}) {
  const { prefs, change } = settings;
  const [panel, setPanel] = useState<Panel | undefined>(target.sourceId ? "sources" : undefined);
  const [sourceId, setSourceId] = useState(target.sourceId);
  const [focused, setFocused] = useState(target.restore?.focused ?? false);
  const [collapsed, setCollapsed] = useState(target.restore?.collapsed ?? false);
  const [narrow, setNarrow] = useState(false);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const outline = useRef<HTMLElement>(null);
  const findInput = useRef<HTMLInputElement>(null);
  const panelFocus = useRef<HTMLButtonElement>(null);
  const sourcePanel = panel === "sources";
  const find = panel === "find";
  const drawer = panel === "outline";
  const useOutline = !focused && (narrow ? drawer : !collapsed);
  const { viewport, current, actions } = useReading(book, target, update, blocked || !!panel);
  const headings = useMemo(() => bookOutline(book), [book]);
  const savePlace = useCallback(() => ({ position: actions.current?.flush(), focused, collapsed }), [actions, focused, collapsed]);
  const openRelated = useCallback((next: ReadingTarget) => related(savePlace(), next), [related, savePlace]);
  const sources = useCallback((id?: string) => { setSourceId(id); setPanel("sources"); }, []);
  const start = useCallback(() => { setPanel(undefined); actions.current?.jump(); }, [actions]);
  const phrase = find ? query : "";
  const { content, count } = useMemo(() => renderDocument({ book, summary, headings, update, query: phrase, sources, related: openRelated, start }),
    [book, summary, headings, update, phrase, sources, openRelated, start]);

  const dismiss = () => {
    setPanel(undefined);
    setQuery("");
    setIndex(0);
  };
  const exitFocus = () => { dismiss(); setFocused(false); };
  const back = () => {
    if (panel) dismiss();
    else if (focused) exitFocus();
    else { actions.current?.flush(); close(); }
    return true;
  };
  const openFind = () => {
    if (sourcePanel) return;
    setPanel("find");
    findInput.current?.focus();
    findInput.current?.select();
  };
  useLibraryControls(controls, true, back, openFind);
  useLayoutEffect(() => {
    const element = root.current;
    if (!element) return;
    const resized = () => {
      const compact = element.getBoundingClientRect().width <= 1000;
      setNarrow(compact);
      if (!compact) setPanel(previous => previous === "outline" ? undefined : previous);
    };
    const observer = new ResizeObserver(resized);
    observer.observe(element);
    resized();
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    if (find) findInput.current?.focus({ preventScroll: true });
    else if (panel) panelFocus.current?.focus({ preventScroll: true });
    else viewport.current?.focus({ preventScroll: true });
  }, [panel, find, viewport, focused]);
  useLayoutEffect(() => {
    if (!useOutline) return;
    const tree = outline.current;
    const active = tree?.querySelector<HTMLElement>('[aria-current="true"]');
    if (!tree || !active) return;
    const bounds = tree.getBoundingClientRect(), row = active.getBoundingClientRect();
    if (row.top < bounds.top + 40) tree.scrollTop += row.top - bounds.top - 48;
    if (row.bottom > bounds.bottom - 8) tree.scrollTop += row.bottom - bounds.bottom + 26;
  }, [current, useOutline]);
  useLayoutEffect(() => {
    const marks = viewport.current?.querySelectorAll<HTMLElement>(`mark[data-hit="${index}"]`);
    if (!marks?.length || !phrase) return;
    for (const mark of marks) mark.classList.add("lib-match");
    actions.current?.engage();
    marks[0].scrollIntoView?.({ block: "center", inline: "nearest" });
    return () => { for (const mark of marks) mark.classList.remove("lib-match"); };
  }, [index, phrase, viewport, actions]);
  const step = (direction: number) => { if (count) setIndex(value => (value + count + direction) % count); };
  const showBar = !focused || find;
  return <div className="lib-reader" ref={root} data-wide={prefs.wide} data-outline={useOutline} data-bar={showBar}>
    <div className="lib-document" inert={sourcePanel || drawer}>
      {showBar ? <header className="lib-toolbar" data-find={find}>
        {!focused && <div className="lib-path">
          <button type="button" onClick={back} aria-label={backLabel}><ArrowLeft size={17}/><span>{backLabel}</span></button>
          <i/><FileText size={19}/>
          <button type="button" translate="no" title={book.title} onClick={start}>{book.title}</button>
        </div>}
        {find ? <div className="lib-find" role="search">
          <input ref={findInput} aria-label="在文档中查找" placeholder="在文档中查找" autoComplete="off" spellCheck={false} maxLength={200} value={query}
            onChange={event => { setIndex(0); setQuery(event.target.value); }}
            onKeyDown={event => { if (event.key === "Enter" && !event.nativeEvent.isComposing) { event.preventDefault(); step(event.shiftKey ? -1 : 1); } }}/>
          <span role="status">{phrase.trim() && `${count ? index + 1 : 0} / ${count}`}</span>
          <button className="lib-icon" type="button" disabled={!count} aria-label="上一处" onClick={() => step(-1)}><ChevronUp size={17}/></button>
          <button className="lib-icon" type="button" disabled={!count} aria-label="下一处" onClick={() => step(1)}><ChevronDown size={17}/></button>
          <button className="lib-icon" type="button" aria-label="关闭查找" onClick={dismiss}><X size={17}/></button>
        </div> : <div className="lib-toolbar-actions">
          {book.revision !== summary.revision && <button type="button" className="lib-link" onClick={() => reload(savePlace())}>有更新</button>}
          {!useOutline && <button className="lib-icon" type="button" aria-label="展开大纲" title="展开大纲" onClick={() => narrow ? setPanel("outline") : setCollapsed(false)}><PanelLeft size={17}/></button>}
          <button className="lib-icon" type="button" aria-label="在文档中查找" title="在文档中查找" onClick={openFind}><Search size={17}/></button>
          <button className="lib-icon" type="button" aria-label="来源" title="来源" onClick={() => sources()}><Quote size={17}/><span>来源</span></button>
          <button className="lib-icon lib-typography" type="button" aria-label="阅读设置" title="阅读设置" aria-expanded={panel === "options"} onClick={() => setPanel("options")}>Aa</button>
          <i/><button className="lib-icon" type="button" aria-label="专注阅读" title="专注阅读" onClick={() => setFocused(true)}><Expand size={16}/></button>
        </div>}
      </header> : <button type="button" className="lib-icon lib-exit-focus" onClick={exitFocus} aria-label="退出专注阅读" title="退出专注阅读"><Shrink size={17}/></button>}
      <div className="lib-reading-viewport" ref={viewport} tabIndex={-1}>
        <article className="lib-manuscript" style={{ fontSize: prefs.size }} aria-label={book.title}>{content}</article>
      </div>
    </div>
    {drawer && <button type="button" className="lib-veil" aria-label="关闭大纲" onClick={dismiss}/>}
    {useOutline && <nav className="lib-outline" ref={outline} aria-label="大纲" inert={sourcePanel}>
      <div className="lib-outline-head">
        <button type="button" onClick={start}>大纲</button>
        <button className="lib-icon" ref={drawer ? panelFocus : undefined} type="button" aria-label="收起大纲" title="收起大纲"
          onClick={() => drawer ? dismiss() : setCollapsed(true)}><PanelLeftClose size={16}/></button>
      </div>
      <div className="lib-tree">{headings.map(heading => <button type="button" key={heading.key} title={heading.title}
        data-sub={heading.sub} aria-current={current === heading.key ? "true" : undefined} translate="no"
        onClick={() => { dismiss(); actions.current?.jump(heading.key); }}><span>{heading.title}</span></button>)}</div>
    </nav>}
    {panel === "options" && <>
      <button type="button" className="lib-veil" aria-label="关闭阅读设置" onClick={dismiss}/>
      <section className="lib-options" aria-label="阅读设置" role="dialog">
        <div className="lib-preference">字号<div className="lib-switch" role="group" aria-label="字号">
          {([15, 16, 18] as const).map(size => <button type="button" key={size} ref={size === prefs.size ? panelFocus : undefined}
            aria-pressed={size === prefs.size} onClick={() => change({ size })}>{size}</button>)}
        </div></div>
        {!narrow && <div className="lib-preference">正文宽度<div className="lib-switch" role="group" aria-label="正文宽度">
          <button type="button" aria-pressed={!prefs.wide} onClick={() => change({ wide: false })}>标准</button>
          <button type="button" aria-pressed={prefs.wide} onClick={() => change({ wide: true })}>宽版</button>
        </div></div>}
        <ThemeChoices {...settings}/>
      </section>
    </>}
    {sourcePanel && <>
      <button type="button" className="lib-veil lib-shaded" aria-label="关闭来源" onClick={dismiss}/>
      <section className="lib-sources" role="dialog" aria-modal="true" aria-label="文档来源">
        <div className="lib-panel-heading"><h2>文档来源</h2><button className="lib-icon" type="button" aria-label="关闭" onClick={dismiss} ref={panelFocus}><X size={18}/></button></div>
        <Sources book={book} id={sourceId} query={target.query} checkAccess={checkAccess} stale={stale}/>
      </section>
    </>}
  </div>;
}

function Sources({ book, id, query, checkAccess, stale }: {
  book: LibraryBook; id?: string; query?: string; checkAccess: ReaderProps["checkAccess"]; stale(): void;
}) {
  const [entries, setEntries] = useState<LibrarySource[]>();
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const picked = useRef<HTMLElement>(null);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setError("");
    void postLibrary("sources", { bookId: book.id, revision: book.revision }, signal).then(({ sources }) => {
      if (signal.aborted) return;
      const byId = new Map(sources.map(source => [source.id, source]));
      if (book.sourceIds.some(key => !byId.has(key))) { stale(); return; }
      setEntries(book.sourceIds.map(key => byId.get(key)!));
    }).catch((failure: unknown) => {
      if (signal.aborted || checkAccess(failure)) return;
      if (statusOf(failure) === 409 || statusOf(failure) === 404) stale();
      else setError(userErrorText(failure, "来源读取失败"));
    });
    return () => controller.abort();
  }, [book, attempt, checkAccess, stale]);
  useLayoutEffect(() => {
    picked.current?.scrollIntoView?.({ block: "center" });
  }, [entries]);
  const chapters = new Map(book.chapters.map(chapter => [chapter.id, chapter.title]));
  return <div className="lib-source-list">
    <h3 translate="no">{book.title}</h3><span>{sourceCount(book)}</span>
    {id && !book.sourceIds.includes(id) && <p role="status">这条来源已失效</p>}
    {!entries?.length ? <LibraryStatus error={error} empty={entries ? "没有可用来源" : undefined} retry={() => setAttempt(value => value + 1)}/> :
      entries.map((source, index) => <div key={source.id}>
        {entries[index - 1]?.chapterId !== source.chapterId && <h3 translate="no">{chapters.get(source.chapterId)}</h3>}
        <section className="lib-reference" data-picked={id === source.id} ref={id === source.id ? picked : undefined}>
          <div><b>[{index + 1}]</b>
            {source.contributor && <span translate="no">{source.contributor}</span>}
            <span>{source.quote ? "原话" : source.origin === "nexagent" || source.origin === "manual" ? "文档摘录" :
              source.origin === "user" || source.origin === "conversation" ? "提取的记忆" : origins[source.origin]}</span>
            <time>更新于 {fullDate.format(source.updatedAt)}</time>
          </div>
          {!!source.title && source.title !== chapters.get(source.chapterId) && <strong translate="no">{source.title}</strong>}
          {source.quote ? <>
            <blockquote translate="no"><Highlight text={source.quote} query={query}/></blockquote>
            <details open={!!query && id === source.id}><summary>提取的记忆</summary><p translate="no"><Highlight text={source.content} query={query}/></p></details>
          </> : <p translate="no"><Highlight text={source.content} query={query}/></p>}
        </section>
      </div>)}
  </div>;
}
