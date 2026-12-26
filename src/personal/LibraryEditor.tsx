import { useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { Bold, Code, FileText, Heading, Link2, List, ListChecks, TextQuote } from "lucide-react";
import type { LibraryBook, LibraryChapter, LibraryCover } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { AgentAvatar } from "./components/AgentAvatar";
import { FeltLibraryMark } from "./components/FeltLibraryMark";
import { LibraryPreview, overviewBody } from "./LibraryDocument";
import { libraryCovers } from "./library-covers";
import { caretBox, insertion, isZeroRect, replaceSelection, wikiLinkMarkup, type Format } from "./library-format";
import { postLibrary, statusOf, useLibraryControls, type LibraryControls, type LibrarySettings, type ReadingTarget } from "./library-ui";
import { Button } from "./ui/Button";
import { ConfirmDialog } from "./ui/Dialog";
import { SegmentedControl } from "./ui/motion";

export interface EditTarget { book?: LibraryBook; chapter?: LibraryChapter }
export type LeaveRef = RefObject<((leave: () => void) => void) | undefined>;
interface Props extends EditTarget {
  controls: LibraryControls;
  settings: LibrarySettings;
  leaveRef: LeaveRef;
  cancel(): void;
  saved(target: ReadingTarget): void;
  checkAccess(error: unknown): boolean;
}

const covers = ["nex", "tech", "work", "read", "travel", "notes"] as const;
const coverLabels: Record<typeof covers[number], string> = {
  nex: "蓝色封面",
  tech: "紫色封面",
  work: "绿色封面",
  read: "绯红封面",
  travel: "暖橙封面",
  notes: "灰蓝封面",
};
const GONE_MESSAGE = "文档已在别处删除或升级，请复制内容后返回刷新";
const tools: [Format, typeof Bold][] = [
  ["标题", Heading], ["加粗", Bold], ["列表", List], ["清单", ListChecks],
  ["引用", TextQuote], ["代码", Code], ["链接页面", Link2],
];

function CoverChooser({ cover, choose }: { cover: LibraryCover; choose(value: LibraryCover): void }) {
  return <div className="lib-covers">
    <FeltLibraryMark cover={cover} size={104}/>
    <div role="group" aria-label="封面">
      {covers.map(key => <button type="button" key={key} aria-label={coverLabels[key]}
        aria-pressed={libraryCovers[key].companion === (libraryCovers[cover] ?? libraryCovers.nex).companion} onClick={() => choose(key)}>
        <AgentAvatar appearance={{ kind: "plush", id: libraryCovers[key].companion }} size={28} showBadge={false}/>
      </button>)}
    </div>
  </div>;
}

function mirrorText(body: string) {
  return body.split(/(^[ \t]*(?:#{1,6}|- \[ \]|-|\d+\.|>)(?=[ \t])|\*\*[^*\n]+\*\*|\[\[[^[\]\n]*\]\]|\[\[|\]\]|\*\*)/gm)
    .map((part, i) => {
      if (!(i % 2)) return part;
      if (part.length > 2 && (part.startsWith("[[") || part.startsWith("**"))) {
        return <span key={i}><span className="lib-syntax">{part.slice(0, 2)}</span>
          <span className={part.startsWith("[[") ? "lib-link-text" : "lib-heavy"}>{part.slice(2, -2)}</span>
          <span className="lib-syntax">{part.slice(-2)}</span></span>;
      }
      return <span key={i} className="lib-syntax">{part}</span>;
    });
}

function Mirror({ body }: { body: string }) {
  return <>{body.split(/(^#{1,6}[ \t]+[^\n]*\n?)/gm).map((part, i) =>
    i % 2 ? <span key={i} className="lib-heavy">{mirrorText(part)}</span> : <span key={i}>{mirrorText(part)}</span>)}{"\u200b"}</>;
}

type LinkQuery = { start: number; end: number; query: string };

export function LibraryEditor({ book, chapter, settings: { prefs }, controls, leaveRef, cancel, saved, checkAccess }: Props) {
  const overview = !book || !!chapter?.isIndex;
  const originalTitle = chapter && book ? overview || !book.wikiBook ? book.title : chapter.title : "";
  const raw = useMemo(() => (chapter?.rawContent ?? "").replace(/\r\n?/g, "\n"), [chapter]);
  const original = useMemo(() => overview ? overviewBody(originalTitle, raw) : raw, [raw, originalTitle, overview]);
  const initialCover = book?.cover ?? "nex";
  const [title, setTitle] = useState(originalTitle);
  const [body, setBody] = useState(original);
  const [cover, setCover] = useState<LibraryCover>(initialCover);
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState(false);
  const saving = useRef(false);
  const [error, setError] = useState("");
  const [conflict, setConflict] = useState(false);
  const [gone, setGone] = useState(false);
  const [loadingLatest, setLoadingLatest] = useState(false);
  const readingLatest = useRef(false);
  const [latest, setLatest] = useState<EditTarget>();
  const [leave, setLeave] = useState<() => void>();
  const [composing, setComposing] = useState(false);
  const [link, setLink] = useState<LinkQuery>();
  const [selected, setSelected] = useState(0);
  const titleField = useRef<HTMLTextAreaElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const mirror = useRef<HTMLDivElement>(null);
  const area = useRef<HTMLTextAreaElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const toolbar = useRef<HTMLDivElement>(null);
  const dirty = title !== originalTitle || body !== original || cover !== initialCover;
  const contentValid = !!title.trim() && (overview || !!body.trim());
  const valid = dirty && contentValid && !busy && !composing;
  const canOverwrite = conflict && !gone && contentValid && !busy && !loadingLatest && !composing;
  const pages = useMemo(() => link ? book?.chapters.filter(page => page.id !== chapter?.id && page.pageSlug &&
    [page.title, page.pageSlug, page.isIndex ? "总览" : ""].some(s => s.toLowerCase().includes(link.query.toLowerCase()))) ?? [] : [],
    [link, book, chapter]);
  const highlighted = useMemo(() => <Mirror body={body}/>, [body]);

  function requestLeave(next: () => void) {
    if (saving.current) return;
    if (dirty) setLeave(() => next);
    else next();
  }
  useLibraryControls(controls, true, () => {
    if (leave) setLeave(undefined);
    else if (link) setLink(undefined);
    else requestLeave(cancel);
    return true;
  }, () => {});
  useLayoutEffect(() => {
    leaveRef.current = requestLeave;
    return () => { leaveRef.current = undefined; };
  });
  useEffect(() => {
    if (!dirty) return;
    const guard = (event: BeforeUnloadEvent) => { event.preventDefault(); event.returnValue = ""; };
    window.addEventListener("beforeunload", guard);
    return () => window.removeEventListener("beforeunload", guard);
  }, [dirty]);

  async function readLatest() {
    if (!book || !chapter) {
      setGone(true);
      throw new Error(GONE_MESSAGE);
    }
    if (readingLatest.current) return undefined;
    readingLatest.current = true;
    setLoadingLatest(true);
    try {
      const current = await api<LibraryBook>("memory/library/book?bookId=" + encodeURIComponent(book.id));
      const page = current.chapters.find(c => c.documentId === chapter.documentId);
      if (!page || page.rawContent === undefined || page.isIndex !== chapter.isIndex || Boolean(current.wikiBook) !== Boolean(book.wikiBook)) {
        setGone(true);
        setLatest(undefined);
        throw new Error(GONE_MESSAGE);
      }
      setGone(false);
      setError("");
      setLatest({ book: current, chapter: page });
      return page;
    } catch (failure) {
      if (statusOf(failure) === 404) {
        setGone(true);
        setLatest(undefined);
        throw new Error(GONE_MESSAGE);
      }
      throw failure;
    } finally {
      readingLatest.current = false;
      setLoadingLatest(false);
    }
  }

  async function save(overwrite = false) {
    const allowed = overwrite ? canOverwrite : valid && !conflict;
    if (!allowed || saving.current || leave) return;
    setBusy(true);
    saving.current = true;
    setError("");
    try {
      const name = title.trim();
      if (!book) {
        const result = await postLibrary("create-book", { title: name, cover, indexContent: body.trim() ? body : "# " + name });
        saved({ bookId: result.bookId, notice: result.warnings[0] });
        return;
      }
      const targetKind = book.wikiBook ? "book" : "legacy_doc";
      const key = book.wikiBook ? book.id : book.chapters.find(c => c.documentId)?.documentId;
      if (!key) throw new Error("页面已变化");
      if (!chapter) {
        const result = await postLibrary("create-page", { book: key, title: name, content: body, targetKind });
        saved({ bookId: result.bookId, chapterId: result.chapterId, notice: result.warnings[0] });
        return;
      }
      const fresh = overwrite ? (latest?.chapter ?? await readLatest()) : chapter;
      if (!fresh) return;
      const expectedVersion = fresh.version;
      const page = book.wikiBook ? chapter.documentId : undefined;
      const update = async () => {
        if (overview) {
          try {
            return await postLibrary("update-book", { book: key, title: name, expectedVersion,
              ...(overwrite || body !== original || name !== originalTitle ? { content: body } : {}),
              ...(overwrite || cover !== initialCover ? { cover } : {}) });
          } catch (failure) {
            if (statusOf(failure) !== 404) throw failure;
            if (name !== originalTitle || cover !== initialCover) throw new Error("当前版本不支持修改书名或封面");
          }
        }
        return postLibrary("update-page", { book: key, targetKind, page, expectedVersion,
          ...(overview ? {} : { title: name }), content: overview && !body.trim() ? "# " + name : body });
      };
      const result = await update();
      saved({ bookId: book.id, chapterId: chapter.id, notice: result.warnings[0] });
    } catch (failure) {
      if (checkAccess(failure)) return;
      if (chapter && statusOf(failure) === 409) { setConflict(true); setGone(false); setLatest(undefined); }
      else setError(userErrorText(failure, "保存失败"));
      if (viewport.current) viewport.current.scrollTop = 0;
    } finally {
      saving.current = false;
      setBusy(false);
    }
  }
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
        event.preventDefault();
        if (!event.isComposing && !root.current?.closest("[inert]")) void save();
      }
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });

  function syncLink(input: HTMLTextAreaElement) {
    const end = input.selectionStart;
    const match = book?.wikiBook && end === input.selectionEnd && /\[\[([^[\]\n|]*)$/.exec(input.value.slice(0, end));
    setLink(match ? { start: match.index, end, query: match[1] } : undefined);
    setSelected(0);
  }
  function format(action: Format) {
    const input = area.current;
    if (!input || composing || busy) return;
    const { value, selectionStart, selectionEnd } = input;
    replaceSelection(input, insertion(value, selectionStart, selectionEnd, action));
    setBody(input.value);
    syncLink(input);
  }
  function choose(page: LibraryChapter) {
    const input = area.current;
    if (!input || !link || composing || busy) return;
    const text = wikiLinkMarkup(page);
    if (!text) return;
    const end = input.value.startsWith("]]", link.end) ? link.end + 2 : link.end;
    const at = link.start + text.length;
    replaceSelection(input, { start: link.start, end, text, from: at, to: at });
    setBody(input.value);
    setLink(undefined);
  }

  useLayoutEffect(() => {
    const field = titleField.current;
    if (!field || preview) return;
    const fit = () => {
      field.style.height = "auto";
      field.style.height = field.scrollHeight + "px";
    };
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(field.parentElement!);
    return () => observer.disconnect();
  }, [title, preview]);

  useLayoutEffect(() => {
    const host = root.current!, scroll = viewport.current!, visual = window.visualViewport;
    const layout = () => {
      const box = host.getBoundingClientRect();
      const bottom = Math.min(box.bottom, visual ? visual.offsetTop + visual.height : window.innerHeight);
      host.style.setProperty("--keyboard", Math.max(0, box.bottom - bottom) + "px");
      const list = menu.current;
      if (!list || !link || !mirror.current) return;
      const caret = caretBox(mirror.current, link.end);
      const top = Math.max(scroll.getBoundingClientRect().top, visual?.offsetTop ?? 0);
      const limit = toolbar.current?.getBoundingClientRect().top ?? bottom;
      if (!caret || isZeroRect(caret)) return;
      if (caret.bottom < top || caret.top > limit) { setLink(undefined); return; }
      const below = limit - caret.bottom - 8, above = caret.top - top - 8;
      const flip = below < Math.min(210, list.scrollHeight) && above > below;
      list.style.maxHeight = Math.max(0, Math.min(210, flip ? above : below)) + "px";
      list.style.left = Math.max(8, Math.min(caret.left - box.left, box.width - list.offsetWidth - 8)) + "px";
      list.style.top = (flip ? caret.top - list.offsetHeight - 4 : caret.bottom + 4) - box.top + "px";
    };
    const revealCaret = () => {
      const input = area.current;
      if (!input || document.activeElement !== input || !mirror.current || input.selectionStart !== input.selectionEnd) return;
      input.scrollTop = 0;
      const caret = caretBox(mirror.current, input.selectionEnd);
      if (!caret || isZeroRect(caret)) return;
      const limit = (toolbar.current?.getBoundingClientRect().top ?? scroll.getBoundingClientRect().bottom) - 10;
      const top = Math.max(scroll.getBoundingClientRect().top, visual?.offsetTop ?? 0) + 8;
      if (caret.bottom > limit) scroll.scrollTop += caret.bottom - limit;
      else if (caret.top < top) scroll.scrollTop += caret.top - top;
    };
    const resized = () => { layout(); revealCaret(); };
    const observer = new ResizeObserver(resized);
    observer.observe(host);
    observer.observe(scroll);
    revealCaret();
    layout();
    scroll.addEventListener("scroll", layout);
    visual?.addEventListener("resize", layout);
    visual?.addEventListener("scroll", layout);
    return () => {
      observer.disconnect();
      scroll.removeEventListener("scroll", layout);
      visual?.removeEventListener("resize", layout);
      visual?.removeEventListener("scroll", layout);
    };
  }, [link, preview, composing, latest, body]);
  useLayoutEffect(() => {
    menu.current?.children[selected]?.scrollIntoView?.({ block: "nearest" });
  }, [selected, link]);

  return <div ref={root} className="lib-reader lib-editor" data-bar="true">
    <header className="lib-toolbar">
      <Button variant="ghost" disabled={busy} onClick={() => requestLeave(cancel)}>取消</Button>
      <span className="lib-editor-book" translate="no">{book?.title}</span>
      {!overview && <SegmentedControl label="编辑模式" value={preview ? "preview" : "edit"}
        options={[{ value: "edit", label: "编辑" }, { value: "preview", label: "预览" }]}
        onChange={mode => {
          setPreview(mode === "preview");
          setLink(undefined);
          if (viewport.current) viewport.current.scrollTop = 0;
        }}/>}
      <Button variant="primary" disabled={!valid || conflict} onClick={() => void save()}>{book ? "保存" : "创建"}</Button>
    </header>
    <div className="lib-reading-viewport" ref={viewport}>
      <article className="lib-manuscript" style={{ fontSize: prefs.size }}>
        {conflict && !gone && <div className="lib-conflict" role="alert">这一页刚在别处改过。
          <button type="button" className="lib-link" disabled={busy || loadingLatest} onClick={() => {
            if (latest) setLatest(undefined);
            else void readLatest().catch(e => { if (!checkAccess(e)) setError(userErrorText(e, "读取失败")); });
          }}>{latest ? "收起" : loadingLatest ? "读取中…" : "查看新内容"}</button>
          <button type="button" className="lib-link" disabled={!canOverwrite} onClick={() => void save(true)}>用我的覆盖</button>
        </div>}
        {latest?.chapter && latest.book && <div className="lib-latest">
          <LibraryPreview book={latest.book} title={overview || !book?.wikiBook ? latest.book.title : latest.chapter.title}
            body={overview ? overviewBody(latest.book.title, latest.chapter.rawContent ?? "") : latest.chapter.rawContent ?? ""}/>
        </div>}
        {error && <p className="lib-editor-error" role="alert">{error}</p>}
        {preview && <LibraryPreview title={title} body={body} book={book}/>}
        <div hidden={preview} inert={busy}>
          {overview && <CoverChooser cover={cover} choose={key =>
            setCover(libraryCovers[key].companion === (libraryCovers[initialCover] ?? libraryCovers.nex).companion ? initialCover : key)}/>}
          <textarea ref={titleField} rows={1} className="lib-edit-title" aria-label={overview ? "书名" : "标题"} placeholder={overview ? "书名" : "标题"}
            autoFocus={!chapter} value={title} maxLength={200} onCompositionStart={() => setComposing(true)} onCompositionEnd={() => setComposing(false)}
            onChange={e => setTitle(e.target.value.replace(/[\r\n]+/g, " "))}
            onKeyDown={e => {
              if (composing || e.nativeEvent.isComposing || e.keyCode === 229) {
                if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); }
                return;
              }
              if (e.key === "Enter") { e.preventDefault(); area.current?.focus(); }
            }}/>
          <div className="lib-write" data-composing={composing}>
            <div className="lib-mirror" aria-hidden="true" translate="no" ref={mirror}>{highlighted}</div>
            <textarea ref={area} autoFocus={!!chapter} aria-label="正文"
              aria-controls={pages.length && !composing ? "lib-page-options" : undefined}
              aria-activedescendant={pages[selected] && !composing ? "lib-page-" + selected : undefined}
              placeholder={overview ? "写点开头，也可以先空着" : "正文"}
              maxLength={50000} rows={1} spellCheck={false} value={body} onChange={e => { setBody(e.target.value); syncLink(e.target); }}
              onCompositionStart={() => setComposing(true)} onCompositionEnd={e => { setComposing(false); syncLink(e.currentTarget); }}
              onClick={e => syncLink(e.currentTarget)} onBlur={() => setLink(undefined)}
              onKeyDown={e => {
                if (composing || e.nativeEvent.isComposing || e.keyCode === 229) {
                  if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); }
                  return;
                }
                if (!link) return;
                if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); setLink(undefined); }
                else if (pages.length && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
                  e.preventDefault();
                  setSelected((selected + (e.key === "ArrowDown" ? 1 : -1) + pages.length) % pages.length);
                } else if (e.key === "Enter" && pages[selected]) { e.preventDefault(); choose(pages[selected]); }
                else if (["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) setLink(undefined);
              }}/>
          </div>
        </div>
        {body.length > 45000 && <div className="lib-length">{body.length} / 50,000</div>}
      </article>
    </div>
    {!preview && <div className="lib-format" ref={toolbar} role="toolbar" aria-label="格式" data-keep-keyboard
      onMouseDown={e => e.preventDefault()}>
      {tools.map(([name, Icon]) => !book?.wikiBook && name === "链接页面" ? null :
        <button key={name} type="button" title={name} aria-label={name} disabled={busy} onClick={() => format(name)}>
          <Icon size={16}/>{name === "链接页面" && <span>{name}</span>}
        </button>)}
    </div>}
    {link && !composing && pages.length > 0 && <div ref={menu} className="lib-pages" id="lib-page-options" role="listbox" aria-label="链接页面"
      data-keep-keyboard onMouseDown={e => e.preventDefault()}>
      {pages.map((page, i) => <button type="button" role="option" id={"lib-page-" + i} tabIndex={-1} aria-selected={selected === i} key={page.id}
        onClick={() => choose(page)}><FileText size={14}/><span>{page.isIndex ? "总览" : page.title}</span></button>)}
    </div>}
    <ConfirmDialog open={!!leave} title="放弃修改？" description="刚才写的内容不会保存。" cancelLabel="继续编辑"
      confirmLabel="放弃" onClose={() => setLeave(undefined)} onConfirm={() => { const next = leave ?? cancel; setLeave(undefined); next(); }}/>
  </div>;
}
