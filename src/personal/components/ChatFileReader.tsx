import { useEffect, useRef, useState } from "react";
import { ChevronLeft, Copy, MessageSquarePlus, Trash2, X } from "lucide-react";
import { api, type FileAnnotation, type PreviewItem } from "../api";
import { userErrorText } from "../../lib/http-errors";

export function ChatFileReader({ botId, path, mobile, close, copy, copied }: {
  botId: string; path: string; mobile: boolean; close: () => void; copy: (value: string) => void; copied: boolean;
}) {
  const [file, setFile] = useState<PreviewItem>();
  const [error, setError] = useState("");
  const [draft, setDraft] = useState<FileAnnotation>();
  const [saving, setSaving] = useState(false);
  const source = useRef<HTMLPreElement>(null);
  const back = useRef<HTMLButtonElement>(null);
  const selection = useRef({ start: 0, end: 0 });
  useEffect(() => {
    const controller = new AbortController();
    void api<PreviewItem>(`preview?${new URLSearchParams({ bot: botId, path })}`, undefined, controller.signal)
      .then(value => { if (!controller.signal.aborted) setFile(value); })
      .catch(cause => { if (!controller.signal.aborted) setError(userErrorText(cause)); });
    return () => controller.abort();
  }, [botId, path]);

  useEffect(() => {
    const trigger = document.activeElement;
    back.current?.focus({ preventScroll: true });
    const remember = () => {
      const selected = window.getSelection(), text = source.current?.firstChild;
      if (!text || !selected?.rangeCount) return;
      const range = selected.getRangeAt(0);
      if (range.startContainer === text && range.endContainer === text) {
        selection.current = { start: range.startOffset, end: range.endOffset };
      }
    };
    document.addEventListener("selectionchange", remember);
    return () => {
      document.removeEventListener("selectionchange", remember);
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus({ preventScroll: true });
    };
  }, []);

  async function change(note: FileAnnotation, remove = false) {
    if (!file?.revision || saving) return;
    setSaving(true);
    setError("");
    try {
      const next = await api<{annotations: FileAnnotation[]}>("preview/annotations" + (remove ? "/delete" : ""), {
        botId, path, revision: file.revision, ...note, body: note.body.trim(),
      });
      setFile({ ...file, annotations: next.annotations });
      if (!remove) {
        selection.current = { start: 0, end: 0 };
        setDraft(undefined);
      }
    } catch (cause) { setError(userErrorText(cause)); }
    finally { setSaving(false); }
  }

  const displayText = file?.formatted ?? file?.content ?? "";
  return <section className="chat-file-reader" aria-label="文件阅读器" onKeyDown={event => {
    if (event.key === "Escape") { event.stopPropagation(); if (draft) setDraft(undefined); else close(); }
  }}>
    <header><button ref={back} type="button" onClick={close} aria-label={mobile ? "返回聊天" : "关闭文件预览"}>{mobile ? <><ChevronLeft size={18}/>返回</> : <X size={17}/>}</button>
      <div className="file-reader-heading"><strong>{file?.title || path.split(/[\\/]/).pop()}</strong><small title={path}>{path}</small></div>
      {file?.exists && <button type="button" onClick={() => copy(file.content)} aria-label="复制文件内容">{copied ? "已复制" : <Copy size={16}/>}</button>}
    </header>
    {error && <p className="file-reader-error" role="alert">{error}</p>}
    <div className="file-reader-body">
      {!file && !error && <p role="status">正在读取文件…</p>}
      {file && (file.exists ? <pre ref={source} className="file-reader-source" tabIndex={0}>{displayText}</pre> : <p role="status">{file.content}</p>)}
      {file?.exists && !file.content && <p>文件为空</p>}
      {file?.truncated && <small>仅显示部分文件内容</small>}
    </div>
    {file?.exists && file.revision && <section className="file-reader-notes" aria-label="文件注释">
      <div className="file-reader-notes-head"><strong>注释{file.annotations?.length ? ` · ${file.annotations.length}` : ""}</strong>
        {!draft && <button type="button" disabled={saving} onPointerDown={e => { if (e.pointerType === "mouse") e.preventDefault(); }} onClick={() => {
          const { start, end } = selection.current;
          setDraft({ id: crypto.randomUUID(), start, end, body: "" });
        }}><MessageSquarePlus size={15}/>添加注释</button>}
      </div>
      {draft && <form onSubmit={e => { e.preventDefault(); void change(draft); }}>
        <small>{draft.end > draft.start ? displayText.slice(draft.start, draft.end) : "整个文件"}</small>
        <textarea aria-label="注释内容" placeholder="写下注释…" maxLength={2000} autoFocus value={draft.body} onChange={e => setDraft({ ...draft, body: e.target.value })}/>
        <div><button type="button" disabled={saving} onClick={() => setDraft(undefined)}>取消</button><button disabled={saving || !draft.body.trim()}>保存</button></div>
      </form>}
      {file.annotations?.map(note => <article key={note.id}><div><small>{note.end > note.start ? displayText.slice(note.start, note.end) : "整个文件"}</small><p>{note.body}</p></div>
        <button type="button" disabled={saving} aria-label="删除文件注释" onClick={() => void change(note, true)}><Trash2 size={15}/></button></article>)}
    </section>}
  </section>;
}
