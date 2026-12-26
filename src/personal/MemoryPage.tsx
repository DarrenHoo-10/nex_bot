import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ChevronLeft, MessageCircle, Pencil, Star } from "lucide-react";
import type { LibraryBook, MemoryDetail, MemoryEntry, MemoryProject } from "../../shared/memory-library";
import { userErrorText } from "../lib/http-errors";
import { api } from "./api";
import { LibraryBlocks } from "./LibraryDocument";
import type { EditTarget } from "./LibraryEditor";
import { fullDate, LibraryStatus, postLibrary } from "./library-ui";
import type { MemoryActions } from "./MemoryActions";
import { memoryTime, Restricted } from "./MemoryList";

export function MemoryPage({ entry, projects, actions, close, edit, checkAccess, openCliSession }: {
  entry: MemoryEntry; projects: MemoryProject[]; actions: MemoryActions;
  close(): void; edit(target: EditTarget): void; checkAccess(error: unknown): boolean; openCliSession?(key: string): void;
}) {
  const [loaded, setLoaded] = useState<{ entry: MemoryEntry; detail: MemoryDetail }>();
  const [error, setError] = useState("");
  const [attempt, retry] = useState(0);
  const [editing, setEditing] = useState(false);
  const back = useRef<HTMLButtonElement>(null);
  const request = useRef<AbortController>(undefined);
  const { id } = entry;
  useLayoutEffect(() => {
    back.current?.focus({ preventScroll: true });
    return () => request.current?.abort();
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setError("");
    void api<MemoryDetail>(`memory/library/memory?id=${encodeURIComponent(id)}`, undefined, signal)
      .then(value => { if (!signal.aborted) setLoaded({ entry, detail: value }); })
      .catch((failure: unknown) => {
        if (signal.aborted || checkAccess(failure)) return;
        setLoaded(undefined);
        setError(userErrorText(failure, "记忆读取失败"));
      });
    return () => controller.abort();
  }, [id, entry, attempt, checkAccess]);
  const detail = loaded?.detail;
  const item = detail ?? entry;
  const freshDetail = loaded?.entry === entry ? loaded.detail : undefined;
  const page = detail?.page;
  const name = projects.find(p => p.key === item.project)?.name ?? "记忆";
  async function openEditor() {
    if (!page) return;
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setEditing(true);
    try {
      const book = await api<LibraryBook>(`memory/library/book?bookId=${encodeURIComponent(page.bookId)}`, undefined, signal);
      if (signal.aborted) return;
      const chapter = book.chapters.find(c => c.id === page.chapterId && c.documentId === page.documentId);
      if (!chapter) throw new Error("记忆已失效");
      edit({ book, chapter });
    } catch (failure) {
      if (!signal.aborted && !checkAccess(failure)) actions.notify({ text: userErrorText(failure, "文档读取失败") });
    } finally {
      if (!signal.aborted) setEditing(false);
    }
  }
  return <article className="lib-memory-page">
    <header>
      <button ref={back} type="button" onClick={close}><ChevronLeft size={19}/><span translate="no">{name}</span></button>
      {!error && <>
        <button className="lib-icon lib-star" type="button" aria-pressed={item.saved} aria-label={item.saved ? "取消收藏" : "收藏"}
          disabled={actions.busy} onClick={() => void actions.run(async signal => {
            await postLibrary("memory-save", { id, saved: !item.saved }, signal);
            if (!signal.aborted) setLoaded(value => value && { ...value, detail: { ...value.detail, saved: !item.saved } });
          })}><Star size={18}/></button>
        {page && <button className="lib-icon" type="button" aria-label="编辑" disabled={editing || actions.busy}
          onClick={() => void openEditor()}><Pencil size={17}/></button>}
        {actions.more({ item: freshDetail ?? entry, page })}
      </>}
    </header>
    {error ? <LibraryStatus error={error} retry={() => retry(n => n + 1)}/> : <>
      <h1 translate="no">{item.title}{item.scope === "restricted" && <Restricted/>}</h1>
      {item.conclusion && <p translate="no">{item.conclusion}</p>}
      {item.open && <div className="lib-outstanding"><span translate="no">还差：{item.open}</span>
        <button type="button" disabled={actions.busy} onClick={() => void actions.run(async signal => {
          await postLibrary("memory-done", { id }, signal);
          if (!signal.aborted) setLoaded(value => value && { ...value, detail: { ...value.detail, open: "" } });
        })}>已解决</button>
      </div>}
      {detail && (detail.sections.length ? detail.sections.map((section, i) => <section key={i} translate="no">
        <h2>{section.title}</h2>
        {section.lines.map((line, j) => <div key={j} className="lib-memory-line">
          <span>{line.text}</span><small data-mine={line.mine}>{line.label}</small>
        </div>)}
      </section>) : detail.blocks.length > 0 && <div className="lib-manuscript"><LibraryBlocks blocks={detail.blocks}/></div>)}
      {!!detail?.origins.length && <section>
        <h2>来自</h2>
        {detail.origins.map(({ title, sessionKey, at }, i) => {
          const body = <><MessageCircle size={16}/><span translate="no">{title}</span><time title={fullDate.format(at)}>{memoryTime(at)}</time></>;
          return sessionKey && openCliSession
            ? <button key={i} className="lib-origin" type="button" onClick={() => openCliSession(sessionKey)}>{body}</button>
            : <div key={i} className="lib-origin">{body}</div>;
        })}
      </section>}
    </>}
  </article>;
}
