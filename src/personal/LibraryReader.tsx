import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import {
  ArrowLeft, ChevronDown, ChevronUp, Expand, FilePlus2, FileText, Pencil, Quote, Search, Shrink, Trash2, Users, X,
} from "lucide-react";
import { SidebarToggleIcon } from "./components/SidebarToggleIcon";
import type { LibraryBook, LibraryBookSummary, LibrarySource } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { bookOutline, renderDocument, sourceCount } from "./LibraryDocument";
import { useReading } from "./library-reading";
import { PRIVACY_CHANGE } from "./workspace-sync";
import { LibraryShare } from "./LibraryShare";
import {
  fullDate, Highlight, LibraryStatus, origins, postLibrary, statusOf, useLibraryControls,
  type LibraryControls, type LibrarySettings, type ReadingTarget, type UpdateReading,
} from "./library-ui";
import { ContextCards, type ContextCardItem, type ContextTone } from "./ui/context-cards";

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
  const [notice, setNotice] = useState(target.notice ?? "");
  const [request, setRequest] = useState({ expected: summary.revision, target });
  const [resumed, setResumed] = useState<ReadingTarget>();
  // Where the reader is; undefined while a page is being edited or shared.
  const place = useRef<(() => NonNullable<ReadingTarget["restore"]>) | undefined>(undefined);
  const shelfRevision = useRef(summary.revision);
  shelfRevision.current = summary.revision;
  const reload = (restore?: ReadingTarget["restore"]) => {
    setBook(undefined);
    setResumed(undefined);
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
  useEffect(() => {
    if (!book) return;
    let controller: AbortController | undefined;
    // The open book may quote withdrawn memory: replace it at the same place, but never under an unsaved edit.
    const changed = () => {
      const saved = place.current?.();
      if (!saved) return;
      controller?.abort();
      controller = new AbortController();
      const { signal } = controller;
      void api<LibraryBook>(`memory/library/book?bookId=${encodeURIComponent(book.id)}`, undefined, signal).then(value => {
        const now = place.current?.();
        if (signal.aborted || !now || value.revision === book.revision) return;
        setResumed({ bookId: book.id, restore: { ...now, position: now.position ?? saved.position, still: true } });
        setBook(value);
        opened(value, shelfRevision.current);
      }).catch((error: unknown) => { if (!signal.aborted) checkAccess(error); });
    };
    window.addEventListener(PRIVACY_CHANGE, changed);
    return () => { controller?.abort(); window.removeEventListener(PRIVACY_CHANGE, changed); };
  }, [book, opened, checkAccess]);
  const withdrawn = book && (book.scope !== summary.scope || (book.revision !== summary.revision &&
    book.chapters.some(c => !summary.chapters.some(next => next.id === c.id))));
  if (!book || withdrawn) return <div className="lib-gate">
    <button className="lib-link" type="button" onClick={props.close}><ArrowLeft size={17}/>{props.backLabel}</button>
    <LibraryStatus error={withdrawn ? "文档已变化" : failure} retry={() => reload()}/>
  </div>;
  return <ReaderView {...props} book={book} target={resumed ?? request.target} place={place} reload={reload} stale={stale} notice={notice} setNotice={setNotice}/>;
}

type Panel = "sources" | "find" | "outline" | "edit" | "create-page" | "share";
function ReaderView({ book, target, place, controls, blocked, update, settings, backLabel, close, related, reload, summary, checkAccess, stale, refresh, notice: editorNotice, setNotice: setEditorNotice }: ReaderProps & {
  book: LibraryBook; place: RefObject<(() => NonNullable<ReadingTarget["restore"]>) | undefined>; reload(restore?: ReadingTarget["restore"]): void; stale(): void; notice: string; setNotice(value: string): void;
}) {
  const { prefs } = settings;
  const [panel, setPanel] = useState<Panel | undefined>(target.sourceId ? "sources" : undefined);
  const [sourceId, setSourceId] = useState(target.sourceId);
  const [focused, setFocused] = useState(target.restore?.focused ?? false);
  const [collapsed, setCollapsed] = useState(target.restore?.collapsed ?? false);
  const [narrow, setNarrow] = useState(false);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const [editorTitle, setEditorTitle] = useState("");
  const [editorSlug, setEditorSlug] = useState("");
  const [editorSummary, setEditorSummary] = useState("");
  const [editorContent, setEditorContent] = useState("");
  const [editorChapterId, setEditorChapterId] = useState<string>();
  const [editorBusy, setEditorBusy] = useState(false);
  const [editorError, setEditorError] = useState("");
  const [confirmDelete, setConfirmDelete] = useState(false);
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
  useLayoutEffect(() => { place.current = panel === "edit" || panel === "create-page" || panel === "share" ? undefined : savePlace; }, [place, panel, savePlace]);
  const openRelated = useCallback((next: ReadingTarget) => related(savePlace(), next), [related, savePlace]);
  const sources = useCallback((id?: string) => { setSourceId(id); setPanel("sources"); }, []);
  const start = useCallback(() => { setPanel(undefined); actions.current?.jump(); }, [actions]);
  const jump = useCallback((anchor: string) => { setPanel(undefined); actions.current?.jump(anchor); }, [actions]);
  const phrase = find ? query : "";
  const { content, count } = useMemo(() => renderDocument({ book, summary, headings, update, query: phrase, sources, related: openRelated, jump, start }),
    [book, summary, headings, update, phrase, sources, openRelated, jump, start]);

  const activeChapter = useMemo(() => {
    const curId = current ? (() => { try { return (JSON.parse(current) as [string])[0]; } catch { return undefined; } })() : undefined;
    return book.chapters.find(c => c.id === curId && c.documentId) ?? book.chapters.find(c => c.documentId) ?? book.chapters[0];
  }, [book.chapters, current]);

  const openCreatePage = () => {
    setEditorTitle("");
    setEditorSlug("");
    setEditorSummary("");
    setEditorContent("");
    setEditorChapterId(undefined);
    setEditorError("");
    setConfirmDelete(false);
    setPanel("create-page");
  };

  const openEditPage = () => {
    const targetChapter = book.wikiBook
      ? activeChapter
      : book.chapters.find(c => c.documentId && c.rawContent !== undefined);
    if (!targetChapter || targetChapter.rawContent === undefined) {
      setEditorNotice("当前文档缺少完整原文，请刷新后重试");
      return;
    }
    setEditorTitle(book.wikiBook ? targetChapter.title : book.title);
    setEditorSlug(targetChapter.pageSlug ?? "");
    setEditorSummary(targetChapter.summary ?? "");
    setEditorContent(targetChapter.rawContent);
    setEditorChapterId(targetChapter.id);
    setEditorError("");
    setConfirmDelete(false);
    setPanel("edit");
  };

  const submitEditor = async () => {
    if (!editorTitle.trim() || !editorContent.trim()) {
      setEditorError("请填写标题和正文");
      return;
    }
    setEditorBusy(true);
    setEditorError("");
    try {
      const targetKind = book.wikiBook ? "book" : "legacy_doc";
      const legacyDocId = book.chapters.find(c => c.documentId)?.documentId;
      const bookKey = book.wikiBook ? book.id : (legacyDocId ?? book.id);
      if (panel === "create-page") {
        const res = await postLibrary("create-page", {
          book: bookKey,
          targetKind,
          title: editorTitle.trim(),
          ...(editorSlug.trim() ? { slug: editorSlug.trim() } : {}),
          ...(editorSummary.trim() ? { summary: editorSummary.trim() } : {}),
          content: editorContent,
        });
        setEditorNotice(res.warnings[0] ?? "");
        setPanel(undefined);
        refresh();
        if (res.bookId !== book.id) {
          related(
            { focused, collapsed },
            { bookId: res.bookId, ...(res.chapterId ? { chapterId: res.chapterId } : {}), ...(res.warnings[0] ? { notice: res.warnings[0] } : {}) },
          );
          return;
        }
        reload();
        return;
      } else {
        const targetChapter = book.wikiBook
          ? (book.chapters.find(c => c.id === editorChapterId) ?? activeChapter)
          : book.chapters.find(c => c.documentId && c.rawContent !== undefined);
        const pageId = book.wikiBook ? targetChapter?.documentId : undefined;
        if (book.wikiBook && !pageId) {
          setEditorError("缺少页面标识，请刷新后重试");
          return;
        }
        const res = await postLibrary("update-page", {
          book: book.wikiBook ? bookKey : (targetChapter?.documentId ?? bookKey),
          targetKind,
          ...(pageId ? { page: pageId } : {}),
          title: editorTitle.trim(),
          summary: editorSummary.trim(),
          content: editorContent,
          ...(targetChapter?.version !== undefined ? { expectedVersion: targetChapter.version } : {}),
        });
        setEditorNotice(res.warnings[0] ?? "");
      }
      setPanel(undefined);
      refresh();
      reload();
    } catch (error) {
      if (!checkAccess(error)) setEditorError(userErrorText(error, "保存失败"));
    } finally {
      setEditorBusy(false);
    }
  };

  const runDelete = async () => {
    const targetKind = book.wikiBook ? "book" : "legacy_doc";
    const targetChapter = book.wikiBook
      ? (book.chapters.find(c => c.id === editorChapterId) ?? activeChapter)
      : book.chapters.find(c => c.documentId && c.rawContent !== undefined);
    const pageId = book.wikiBook ? targetChapter?.documentId : undefined;
    if (book.wikiBook && !pageId) {
      setEditorError("缺少页面标识，请刷新后重试");
      return;
    }
    setEditorBusy(true);
    setEditorError("");
    try {
      const res = await postLibrary("delete", {
        book: book.wikiBook ? book.id : (targetChapter?.documentId ?? book.id),
        targetKind,
        ...(pageId ? { page: pageId } : {}),
        ...(targetChapter?.version !== undefined ? { expectedVersion: targetChapter.version } : {}),
      });
      setPanel(undefined);
      refresh();
      if (res.bookDeleted) close();
      else reload();
    } catch (error) {
      if (!checkAccess(error)) setEditorError(userErrorText(error, "删除失败"));
    } finally {
      setEditorBusy(false);
      setConfirmDelete(false);
    }
  };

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
          {!useOutline && <button className="lib-icon" type="button" aria-label="展开大纲" title="展开大纲" onClick={() => narrow ? setPanel("outline") : setCollapsed(false)}><SidebarToggleIcon direction="expand" size={17}/></button>}
          {book.editable && <button className="lib-icon" type="button" aria-label="新建专题页" title="新建专题页" onClick={openCreatePage}><FilePlus2 size={17}/></button>}
          {book.editable && activeChapter?.rawContent !== undefined && <button className="lib-icon" type="button" aria-label="编辑当前页" title="编辑当前页" onClick={openEditPage}><Pencil size={16}/></button>}
          {activeChapter?.documentId && <button className="lib-icon" type="button" aria-label="可用范围" title="可用范围" onClick={() => setPanel("share")}><Users size={17}/></button>}
          <button className="lib-icon" type="button" aria-label="在文档中查找" title="在文档中查找" onClick={openFind}><Search size={17}/></button>
          <button className="lib-icon" type="button" aria-label="来源" title="来源" onClick={() => sources()}><Quote size={17}/><span>来源</span></button>
          <i/><button className="lib-icon" type="button" aria-label="专注阅读" title="专注阅读" onClick={() => setFocused(true)}><Expand size={16}/></button>
        </div>}
      </header> : <button type="button" className="lib-icon lib-exit-focus" onClick={exitFocus} aria-label="退出专注阅读" title="退出专注阅读"><Shrink size={17}/></button>}
      {editorNotice && <div className="lib-editor-notice" role="status">
        <span>{editorNotice}</span>
        <button type="button" className="lib-icon" aria-label="关闭提示" onClick={() => setEditorNotice("")}><X size={15}/></button>
      </div>}
      <div className="lib-reading-viewport" ref={viewport} tabIndex={-1}>
        <article className="lib-manuscript" style={{ fontSize: prefs.size }} aria-label={book.title}>{content}</article>
      </div>
    </div>
    {drawer && <button type="button" className="lib-veil" aria-label="关闭大纲" onClick={dismiss}/>}
    {useOutline && <nav className="lib-outline" ref={outline} aria-label="大纲" inert={sourcePanel}>
      <div className="lib-outline-head">
        <button type="button" onClick={start}>大纲</button>
        <button className="lib-icon" ref={drawer ? panelFocus : undefined} type="button" aria-label="收起大纲" title="收起大纲"
          onClick={() => drawer ? dismiss() : setCollapsed(true)}><SidebarToggleIcon direction="collapse" size={16}/></button>
      </div>
      <div className="lib-tree">{headings.map(heading => <button type="button" key={heading.key} title={heading.title}
        data-sub={heading.sub} aria-current={current === heading.key ? "true" : undefined} translate="no"
        onClick={() => { dismiss(); actions.current?.jump(heading.key); }}><span>{heading.title}</span></button>)}</div>
    </nav>}
    {sourcePanel && <>
      <button type="button" className="lib-veil lib-shaded" aria-label="关闭来源" onClick={dismiss}/>
      <section className="lib-sources" role="dialog" aria-modal="true" aria-label="文档来源">
        <div className="lib-panel-heading"><h2>文档来源</h2><button className="lib-icon" type="button" aria-label="关闭" onClick={dismiss} ref={panelFocus}><X size={18}/></button></div>
        <Sources book={book} id={sourceId} query={target.query} checkAccess={checkAccess} stale={stale}/>
      </section>
    </>}
    {panel === "share" && activeChapter?.documentId && <>
      <button type="button" className="lib-veil lib-shaded" aria-label="关闭可用范围" onClick={dismiss}/>
      <LibraryShare documentId={activeChapter.documentId} close={dismiss} checkAccess={checkAccess} closeRef={panelFocus}/>
    </>}
    {(panel === "edit" || panel === "create-page") && <>
      <button type="button" className="lib-veil lib-shaded" aria-label="关闭编辑" onClick={dismiss}/>
      <section className="lib-editor-modal" role="dialog" aria-modal="true" aria-label={panel === "create-page" ? "新建专题页" : "编辑页面"}>
        <div className="lib-panel-heading">
          <h2>{panel === "create-page" ? "新建专题页" : "编辑页面"}</h2>
          <button className="lib-icon" type="button" aria-label="关闭" onClick={dismiss} ref={panelFocus}><X size={18}/></button>
        </div>
        <div className="lib-editor-body">
          <label className="lib-field"><span>标题</span><input value={editorTitle} maxLength={200} onChange={e => setEditorTitle(e.target.value)}/></label>
          {panel === "create-page" && <label className="lib-field"><span>页标识（可选，用于 [[双链]]）</span><input value={editorSlug} maxLength={64} placeholder="例如 tokens" onChange={e => setEditorSlug(e.target.value)}/></label>}
          <label className="lib-field"><span>摘要（可选）</span><input value={editorSummary} maxLength={300} onChange={e => setEditorSummary(e.target.value)}/></label>
          <label className="lib-field"><span>正文（Markdown，支持 [[页标识]] 互链）</span><textarea rows={14} value={editorContent} onChange={e => setEditorContent(e.target.value)}/></label>
          {editorError && <p className="lib-editor-error" role="alert">{editorError}</p>}
        </div>
        <div className="lib-editor-actions">
          {panel === "edit" && (confirmDelete ? <button type="button" className="lib-danger" disabled={editorBusy} onClick={() => void runDelete()}>确认删除</button>
            : <button type="button" className="lib-danger-ghost" disabled={editorBusy} onClick={() => setConfirmDelete(true)}><Trash2 size={15}/>删除</button>)}
          <div className="lib-editor-spacer"/>
          <button type="button" disabled={editorBusy} onClick={dismiss}>取消</button>
          <button type="button" className="lib-primary" disabled={editorBusy} onClick={() => void submitEditor()}>{editorBusy ? "保存中…" : "保存"}</button>
        </div>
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
  // One group of context cards per chapter, numbered as the document cites them (§9.6).
  const groups: { chapterId: string; cards: ContextCardItem[] }[] = [];
  entries?.forEach((source, index) => {
    const kind = sourceKind(source), chapter = chapters.get(source.chapterId);
    const card: ContextCardItem = {
      key: source.id, className: "lib-reference", number: index + 1,
      title: <span translate="no">{source.title && source.title !== chapter ? source.title : kind.label}</span>,
      chars: (source.quote ?? source.content).length,
      body: source.quote ? <>
        <blockquote translate="no"><Highlight text={source.quote} query={query}/></blockquote>
        <details open={!!query && id === source.id}><summary>提取的记忆</summary><p translate="no"><Highlight text={source.content} query={query}/></p></details>
      </> : <p translate="no"><Highlight text={source.content} query={query}/></p>,
      badge: kind.badge, tone: kind.tone,
      source: source.contributor ? `${kind.label} · ${source.contributor}` : kind.label,
      meta: `更新于 ${fullDate.format(source.updatedAt)}`,
      picked: id === source.id, ref: id === source.id ? picked : undefined,
    };
    const last = groups.at(-1);
    if (last?.chapterId === source.chapterId) last.cards.push(card);
    else groups.push({ chapterId: source.chapterId, cards: [card] });
  });
  return <div className="lib-source-list">
    <h3 translate="no">{book.title}</h3><span>{sourceCount(book)}</span>
    {id && !book.sourceIds.includes(id) && <p role="status">这条来源已失效</p>}
    {!entries?.length ? <LibraryStatus error={error} empty={entries ? "没有可用来源" : undefined} retry={() => setAttempt(value => value + 1)}/> :
      groups.map(group => <ContextCards key={group.chapterId} header={<span translate="no">{chapters.get(group.chapterId)}</span>} items={group.cards}/>)}
  </div>;
}

/** What a source is: said verbatim, an excerpt of a document, a memory drawn from conversation. */
function sourceKind(source: LibrarySource): { label: string; badge: string; tone: ContextTone } {
  if (source.quote) return { label: "原话", badge: "原", tone: "ink" };
  if (source.origin === "nexagent" || source.origin === "manual") return { label: "文档摘录", badge: "文", tone: "blue" };
  if (source.origin === "user" || source.origin === "conversation") return { label: "提取的记忆", badge: "忆", tone: "amber" };
  return { label: origins[source.origin], badge: origins[source.origin].slice(0, 1), tone: "gray" };
}
