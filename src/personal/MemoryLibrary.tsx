import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from "react";
import { ArrowLeft } from "lucide-react";
import type { LibraryBook, LibraryChapter, LibraryReadingUpdate, MemoryFeed, MemoryShelf } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { LibraryEditor, type EditTarget, type LeaveRef } from "./LibraryEditor";
import { LibraryReader } from "./LibraryReader";
import { LibraryShelf } from "./LibraryShelf";
import { useMemoryActions } from "./MemoryActions";
import { MemoryPage } from "./MemoryPage";
import { pageMove } from "./ui/page-move";
import { PRIVACY_CHANGE } from "./workspace-sync";
import {
  LibraryStatus, postLibrary, statusOf, useLibrarySettings, type LibraryControls, type ReadingTarget,
} from "./library-ui";

interface Props {
  leaveRef: LeaveRef;
  backRef: RefObject<(() => boolean) | undefined>;
  account(compact: boolean): ReactNode;
  dark: boolean;
  blocked: boolean;
  privacyEpoch: number;
  onExit(): void;
  onSettings(): void;
  openCliSession?(key: string): void;
  initialTarget?: { selectedId?: string; itemId?: string; fromReply?: boolean };
}

export function MemoryLibrary({ backRef, leaveRef, account, dark, blocked, onExit, onSettings, initialTarget, openCliSession, privacyEpoch }: Props) {
  const [shelf, setShelf] = useState<MemoryShelf>();
  const [feed, setFeed] = useState<MemoryFeed>();
  const [failure, setFailure] = useState("");
  const [refreshId, setRefreshId] = useState(0);
  const [editor, setEditor] = useState<EditTarget>();
  const [stack, setStack] = useState<ReadingTarget[]>([]);
  const [memoryId, browse] = useState<string>();
  const replacement = useRef<{ id: string; next: string }>(undefined);
  const wanted = useRef(initialTarget?.selectedId ?? initialTarget?.itemId);
  const fromReply = useRef(initialTarget?.fromReply);
  const controls = useRef<LibraryControls["current"]>(undefined);
  const writes = useRef(new AbortController());
  const shelfRead = useRef<AbortController>(undefined);
  const initialized = useRef(false);
  const prefs = useLibrarySettings();
  const refresh = useCallback(() => {
    shelfRead.current?.abort();
    setRefreshId(value => value + 1);
  }, []);
  // Retention-only epochs do not always dispatch PRIVACY_CHANGE.
  const lastEpoch = useRef(privacyEpoch);
  useLayoutEffect(() => {
    if (lastEpoch.current === privacyEpoch) return;
    lastEpoch.current = privacyEpoch;
    refresh();
  }, [privacyEpoch, refresh]);
  const target = stack.at(-1);
  const summary = shelf?.books.find(book => book.id === target?.bookId);

  const skipFlush = useRef(false);
  const fail = useCallback((error: unknown, discardPending = false) => {
    if (discardPending) skipFlush.current = true;
    shelfRead.current?.abort();
    writes.current.abort();
    writes.current = new AbortController();
    setEditor(undefined);
    setFeed(undefined);
    setShelf(undefined);
    setStack([]);
    browse(undefined);
    setFailure(userErrorText(error, "知识库读取失败"));
  }, []);
  const checkAccess = useCallback((error: unknown) => {
    if (statusOf(error) !== 401 && statusOf(error) !== 403) return false;
    fail(error, true);
    return true;
  }, [fail]);
  const actions = useMemoryActions({ feed, refresh, checkAccess, replaced(id, next) {
    if (next) {
      // A correction can change the id. Switch only when the new feed is ready.
      if (memoryId === id && next !== id) replacement.current = { id, next };
    } else {
      browse(current => current === id ? undefined : current);
      fromReply.current = false;
    }
  } });
  const { notify, hidden, reset, flush, cancelPending } = actions;
  const visible = useMemo(() => {
    if (!feed || !hidden.length) return feed;
    const removed = feed.items.filter(item => hidden.includes(item.id));
    return {
      ...feed, items: feed.items.filter(item => !hidden.includes(item.id)),
      projects: feed.projects.map(p => ({ ...p, count: p.count - removed.filter(item => item.project === p.key).length })),
    };
  }, [feed, hidden]);
  const entry = visible?.items.find(item => item.id === memoryId);

  const loaded = !!shelf;
  useLayoutEffect(() => {
    if (loaded) { skipFlush.current = false; return; }
    if (skipFlush.current) { skipFlush.current = false; cancelPending(); }
    else void flush();
    reset();
  }, [loaded, flush, cancelPending, reset]);
  useLayoutEffect(() => {
    writes.current = new AbortController();
    return () => writes.current.abort();
  }, []);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const foreground = () => {
      clearTimeout(timer);
      if (!document.hidden) timer = setTimeout(refresh, 120);
    };
    const expired = () => { clearTimeout(timer); fail(new Error("登录已失效"), true); };
    window.addEventListener("focus", foreground);
    // Every correction and deletion of the owner arrives here too: read again in place, and keep the page as it is until then.
    window.addEventListener(PRIVACY_CHANGE, refresh);
    window.addEventListener("nex-session-expired", expired);
    document.addEventListener("visibilitychange", foreground);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("focus", foreground);
      window.removeEventListener(PRIVACY_CHANGE, refresh);
      window.removeEventListener("nex-session-expired", expired);
      document.removeEventListener("visibilitychange", foreground);
    };
  }, [refresh, fail]);

  useEffect(() => {
    if (failure || editor) return;
    const timer = setInterval(() => { if (!document.hidden) refresh(); }, 35_000);
    return () => clearInterval(timer);
  }, [failure, editor, refresh]);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    shelfRead.current = controller;
    setFailure("");
    void Promise.all([
      api<MemoryShelf>("memory/library/shelf", undefined, signal),
      api<MemoryFeed>("memory/library/memories", undefined, signal),
    ]).then(([value, memories]) => {
      if (signal.aborted) return;
      if (value.needsBaseline && !initialized.current) {
        initialized.current = true;
        const lifetime = writes.current.signal;
        void postLibrary("reading-state", { initialize: value.revision }, lifetime).catch((error: unknown) => {
          if (!lifetime.aborted && !checkAccess(error)) initialized.current = false;
        });
      }
      setShelf(value);
      setFeed(memories);
      const changed = replacement.current;
      if (changed) {
        replacement.current = undefined;
        browse(current => current === changed.id ? changed.next : current);
      }
      const id = wanted.current;
      wanted.current = undefined;
      if (!id) {
        setStack(entries => entries.filter(entry => value.books.some(item => item.id === entry.bookId)));
        return;
      }
      if (memories.items.some(item => item.id === id)) { browse(id); return; }
      const documentId = id.startsWith("document:") ? id.slice("document:".length) : undefined;
      const book = documentId ? value.books.find(b => b.chapters.some(c => c.documentId === documentId)) : undefined;
      if (book) setStack([{ bookId: book.id, chapterId: book.chapters.find(c => c.documentId === documentId)?.id }]);
      else browse(id);
    }).catch((error: unknown) => {
      if (signal.aborted || checkAccess(error)) return;
      // A transient foreground refresh failure must not discard an unsaved draft.
      if (leaveRef.current) notify({ text: userErrorText(error, "知识库读取失败") });
      else fail(error);
    });
    return () => controller.abort();
  }, [refreshId, fail, checkAccess, leaveRef, notify]);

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
      notify({ text: userErrorText(error, "阅读状态保存失败") });
      return false;
    }
  }, [checkAccess, refresh, notify]);


  // A freshly opened book may be newer than the shelf. Retain metadata only.
  const opened = useCallback((book: LibraryBook, expectedRevision: string) => {
    setShelf(previous => previous && ({ ...previous, books: previous.books.map(item => {
      if (item.id !== book.id || item.revision !== expectedRevision) return item;
      return {
        id: book.id, title: book.title, revision: book.revision, scope: book.scope, updatedAt: book.updatedAt,
        kind: book.kind ?? item.kind, preview: book.preview ?? item.preview,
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
  const closeMemory = () => {
    if (fromReply.current) onExit();
    else browse(undefined);
  };
  const closeBook = () => {
    if (stack.length === 1 && fromReply.current) onExit();
    else setStack(current => current.slice(0, -1));
  };
  // Leaving the library altogether moves the page itself (onExit).
  const leaveMemory = () => fromReply.current ? closeMemory() : pageMove("pop", closeMemory);
  const leaveBook = () => stack.length === 1 && fromReply.current ? closeBook() : pageMove("pop", closeBook);
  const back = () => {
    if (actions.back() || controls.current?.back()) return true;
    if (target) leaveBook();
    else if (memoryId) leaveMemory();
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
    {!shelf || !visible ? !editor && <div className="lib-gate">
      <button className="lib-link" type="button" onClick={onExit}><ArrowLeft size={17}/>返回 NexBot</button>
      <LibraryStatus error={failure} retry={refresh}/>
    </div> : <>
      <LibraryShelf active={!target && !editor} shelf={shelf} feed={visible} controls={controls} account={account} actions={actions}
        onExit={onExit} onSettings={onSettings} create={() => setEditor({})} checkAccess={checkAccess}
        initialDocuments={!!target} open={next => pageMove("push", () => setStack([next]))}
        browse={id => { const show = () => { fromReply.current = false; browse(id); }; if (id) pageMove("push", show); else show(); }}>
        {!editor && memoryId && (entry
          ? <MemoryPage key={entry.id} entry={entry} projects={visible.projects} actions={actions}
              close={leaveMemory} edit={setEditor} checkAccess={checkAccess} openCliSession={openCliSession}/>
          : <div className="lib-gate">
              <button type="button" className="lib-link" onClick={leaveMemory}><ArrowLeft size={17}/>返回</button>
              <LibraryStatus empty="记忆已失效"/>
            </div>)}
      </LibraryShelf>
      {!editor && target && !summary && <LibraryStatus/>}
      {!editor && target && summary && <LibraryReader edit={editPage} key={`${stack.length}:${target.bookId}`} target={target} summary={summary} blocked={blocked}
        controls={controls} settings={prefs} update={update} opened={opened} checkAccess={checkAccess} refresh={refresh}
        backLabel={stack.length > 1 ? "返回文档" : "资料"} close={leaveBook} related={(restore, next) => pageMove("push", () => openRelated(restore, next))}/>}
      {actions.layers}
    </>}
    {editor && <LibraryEditor {...editor} checkAccess={checkAccess} controls={controls} leaveRef={leaveRef} settings={prefs}
      cancel={() => setEditor(undefined)}
      saved={next => {
        if (!memoryId) setStack(current => {
          const previous = current.at(-1);
          return [...current.slice(0, -1), { ...(previous?.query ? { query: previous.query } : {}), ...next }];
        });
        else if (next.notice) notify({ text: next.notice });
        setEditor(undefined);
        refresh();
      }}/>}
  </section>;
}
