// The NexAgent file viewer: one right-side tab per file a reply named.
// Text shows with line numbers and jumps to the referenced line; Markdown and
// HTML render by default (HTML runs in a sandboxed page with its folder's assets);
// images and video show directly. On the computer that runs the session the
// "⋯" menu also opens the file with its default app or shows it in its folder.
import { lazy, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Expand, MoreHorizontal, RefreshCw, Shrink } from "lucide-react";
import type { CliSessionKey, CliSessionView } from "../../../shared/cli-agents";
import { fileFolder, relativeInside, resolveFileRef, type CliFileView, type FileRef } from "../../../shared/cli-files";
import type { FileSyntaxSpan } from "../../../shared/chat-file-formats";
import { copyText } from "../../lib/copy-text";
import { desktop } from "../api";
import type { OpenFileHandler } from "../AgentDesktop";
import { cliErrorText, fetchFile, filePage, fileRawUrl } from "./api";
import { pageMeta, rememberPageMeta } from "./page-meta";
import "./file-tab.css";

const RichText = lazy(() => import("../AgentDesktop").then((module) => ({ default: module.RichText })));

export interface FileTabTarget {
  id: string;
  /** the session whose computer and folder the path belongs to */
  key: CliSessionKey;
  ref: FileRef;
  /** a link inside a Markdown file resolves against that file's folder */
  base?: string;
  /** bumped when the same file is opened again (another line) */
  nonce: number;
}

export function fileTabTitle(target: Pick<FileTabTarget, "ref">): string {
  return target.ref.path.split(/[\\/]/).filter(Boolean).pop() || target.ref.path;
}

function size(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function ago(ms: number, now = Date.now()): string {
  const minutes = Math.round((now - ms) / 60_000);
  if (minutes < 1) return "刚刚修改";
  if (minutes < 60) return `${minutes} 分钟前修改`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} 小时前修改`;
  return new Date(ms).toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" }) + " 修改";
}

function highlighted(text: string, spans?: FileSyntaxSpan[]): ReactNode {
  if (!spans?.length) return text;
  const parts: ReactNode[] = [];
  let offset = 0;
  for (const { start, end, kind } of spans) {
    if (start < offset || end <= start || end > text.length) continue;
    if (start > offset) parts.push(text.slice(offset, start));
    parts.push(<span data-syntax={kind} key={start}>{text.slice(start, end)}</span>);
    offset = end;
  }
  parts.push(text.slice(offset));
  return parts;
}

/** Source with a line gutter; the referenced lines are marked and scrolled into view. */
function FileSource({ content, highlights, line, endLine }: { content: string; highlights?: FileSyntaxSpan[]; line?: number; endLine?: number }) {
  const box = useRef<HTMLDivElement>(null);
  const count = useMemo(() => content.split("\n").length, [content]);
  const gutter = useMemo(() => Array.from({ length: count }, (_, index) => index + 1).join("\n"), [count]);
  const body = useMemo(() => highlighted(content, highlights), [content, highlights]);
  const target = line && line <= count ? line : undefined;
  useLayoutEffect(() => {
    const element = box.current, mark = element?.querySelector<HTMLElement>(".na-file-hit");
    if (element && mark) element.scrollTop = Math.max(0, mark.offsetTop - element.clientHeight / 3);
  }, [target, content]);
  return <div className="na-file-code" ref={box} tabIndex={0}>
    <div className="na-file-lines">
      <pre className="na-file-gutter" aria-hidden="true">{gutter}</pre>
      <pre className="na-file-source"><code>{body}</code></pre>
      {target ? <div className="na-file-hit" style={{ top: `calc(${target - 1} * var(--na-file-lh))`, height: `calc(${Math.max(1, Math.min(endLine ?? target, count) - target + 1)} * var(--na-file-lh))` }}/> : null}
    </div>
  </div>;
}

type Mode = "view" | "source";

export function FileTab({ target, session, deviceName, local, onOpenFile, onTitle }: {
  target: FileTabTarget;
  session?: CliSessionView;
  deviceName?: string;
  /** this client is the computer that runs the session */
  local: boolean;
  onOpenFile: (key: CliSessionKey, ref: FileRef, external: boolean, base?: string) => void;
  /** an HTML page's own <title>, which names its tab */
  onTitle?: (title: string) => void;
}) {
  const requested = target.base ? resolveFileRef(target.base, target.ref.path) : target.ref.path;
  const [view, setView] = useState<CliFileView>();
  const [error, setError] = useState("");
  const [reload, setReload] = useState(0);
  const [mode, setMode] = useState<Mode>("view");
  const [page, setPage] = useState<{ url: string; error?: string }>();
  // the open file takes over the conversation area in place: the iframe is not moved, so the page keeps its state
  const [full, setFull] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number }>();
  const [notice, setNotice] = useState("");
  const menuButton = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    const controller = new AbortController();
    setError(""); setPage(undefined);
    fetchFile(target.key, requested, controller.signal)
      .then((file) => { if (!controller.signal.aborted) setView(file); })
      .catch((cause: unknown) => { if (!controller.signal.aborted) { setView(undefined); setError(cliErrorText(cause, "读取文件失败")); } });
    return () => controller.abort();
  }, [target.key, requested, reload]);

  // a page preview needs its own address; asked for once the file is known to be HTML
  useEffect(() => {
    if (view?.kind !== "html" || mode !== "view") return;
    let live = true;
    filePage(target.key, view.path)
      .then((answer) => { if (live) setPage({ url: answer.url }); })
      .catch((cause: unknown) => { if (live) setPage({ url: "", error: cliErrorText(cause, "无法预览这个页面") }); });
    return () => { live = false; };
  }, [view, mode, target.key]);

  useEffect(() => { setMode("view"); }, [requested]);
  useEffect(() => {
    if (!full) return;
    const exit = (event: KeyboardEvent) => { if (event.key === "Escape") { event.stopPropagation(); setFull(false); } };
    window.addEventListener("keydown", exit, true);
    return () => window.removeEventListener("keydown", exit, true);
  }, [full]);
  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => setNotice(""), 1800);
    return () => clearTimeout(timer);
  }, [notice]);

  const name = view?.name ?? (requested.split(/[\\/]/).filter(Boolean).pop() || requested);
  const meta = useMemo(() => view?.kind === "html" && view.content ? pageMeta(view.content) : undefined, [view]);
  useEffect(() => {
    if (!meta || !view) return;
    rememberPageMeta(target.key, view.path, meta);
    if (meta.title) onTitle?.(meta.title);
  }, [meta, view, target.key, onTitle]);
  const absolute = view?.path ?? (session?.cwd ? resolveFileRef(session.cwd, requested) : requested);
  const folder = fileFolder(absolute);
  // inside the project: its path from the project folder (the project's own name at its root)
  const inProject = session?.cwd ? relativeInside(session.cwd, folder) : undefined;
  const shownFolder = inProject === undefined ? folder : inProject || (session?.cwd.split(/[\\/]/).filter(Boolean).pop() ?? folder);
  const switchable = view?.kind === "html" || view?.kind === "markdown";
  const canOpenLocally = local && !!desktop?.openPath;

  async function localAction(action: "open" | "reveal") {
    setMenu(undefined);
    const call = action === "open" ? desktop?.openPath : desktop?.revealPath;
    if (!call) return;
    try {
      const result = await call(absolute);
      if (!result.ok) setNotice(result.error || "无法打开");
    } catch { setNotice("无法打开"); }
  }
  async function copyPath() {
    setMenu(undefined);
    setNotice(await copyText(absolute) === "copied" ? "已复制路径" : "复制失败");
  }

  let body: ReactNode;
  if (error) {
    body = <div className="na-file-state" role="alert"><b>{error}</b>
      <span className="na-file-state-actions">
        <button type="button" onClick={() => setReload((value) => value + 1)}>重新读取</button>
        {canOpenLocally && !/不存在/.test(error) ? <button type="button" onClick={() => void localAction("open")}>用默认应用打开</button> : null}
        {canOpenLocally && !/不存在/.test(error) ? <button type="button" onClick={() => void localAction("reveal")}>在文件夹中显示</button> : null}
      </span>
    </div>;
  } else if (!view) {
    body = <div className="na-file-state" role="status">正在读取…</div>;
  } else if (view.kind === "html" && mode === "view") {
    body = page?.error ? <div className="na-file-state" role="alert"><b>{page.error}</b></div>
      : page?.url ? <iframe key={page.url + reload} className="na-file-page" src={page.url} title={name} sandbox="allow-scripts allow-forms allow-modals" referrerPolicy="no-referrer"/>
      : <div className="na-file-state" role="status">正在打开页面…</div>;
  } else if (view.kind === "markdown" && mode === "view") {
    const base = fileFolder(view.path);
    const open: OpenFileHandler = (ref, external) => onOpenFile(target.key, ref, external, base);
    body = <div className="na-file-markdown"><Suspense fallback={<pre className="cli-plain">{view.content}</pre>}><RichText value={view.content ?? ""} onOpenFile={open}/></Suspense></div>;
  } else if (view.kind === "image") {
    body = <div className="na-file-media"><img src={fileRawUrl(target.key, view.path)} alt={name}/></div>;
  } else if (view.kind === "video" || view.kind === "audio") {
    body = <div className="na-file-media">{view.kind === "video" ? <video src={fileRawUrl(target.key, view.path)} controls playsInline/> : <audio src={fileRawUrl(target.key, view.path)} controls/>}</div>;
  } else if (view.kind === "pdf" || view.kind === "binary") {
    body = <div className="na-file-state"><b>无法预览这种文件</b><span>{size(view.size)}</span>
      <span className="na-file-state-actions">
        {canOpenLocally ? <button type="button" onClick={() => void localAction("open")}>用默认应用打开</button>
          : <a href={fileRawUrl(target.key, view.path, true)} download={name}>下载</a>}
      </span>
    </div>;
  } else {
    body = <FileSource content={view.content ?? ""} highlights={view.highlights} line={target.ref.line} endLine={target.ref.endLine}/>;
  }

  return <section className="na-file" data-full={full || undefined} aria-label={`文件：${name}`}>
    <header className="na-file-head">
      <div className="na-file-title"><strong title={absolute}>{meta?.title || name}</strong><small title={absolute}>{meta?.title ? `${shownFolder} · ${name}` : shownFolder}</small></div>
      {switchable ? <span className="na-file-mode" role="group" aria-label="显示方式">
        <button type="button" aria-pressed={mode === "view"} onClick={() => setMode("view")}>预览</button>
        <button type="button" aria-pressed={mode === "source"} onClick={() => setMode("source")}>源码</button>
      </span> : null}
      <button type="button" className="na-file-icon" title="重新读取" aria-label="重新读取" onClick={() => setReload((value) => value + 1)}><RefreshCw size={14}/></button>
      {view?.kind === "html" ? <button type="button" className="na-file-icon" title={full ? "还原" : "放大"} aria-label={full ? "还原" : "放大"} onClick={() => setFull((value) => !value)}>{full ? <Shrink size={14}/> : <Expand size={14}/>}</button> : null}
      <button type="button" ref={menuButton} className="na-file-icon" title="更多" aria-label="更多" aria-haspopup="menu" aria-expanded={!!menu}
        onClick={() => { const box = menuButton.current?.getBoundingClientRect(); setMenu(menu || !box ? undefined : { x: box.right, y: box.bottom + 4 }); }}><MoreHorizontal size={15}/></button>
    </header>
    <div className="na-file-body">{body}</div>
    {view ? <footer className="na-file-foot">
      <i aria-hidden="true"/>
      <span>{[deviceName, ago(view.updatedAt), size(view.size), view.truncated ? "只显示开头部分" : ""].filter(Boolean).join(" · ")}</span>
    </footer> : null}
    {notice ? <div className="na-file-notice" role="status">{notice}</div> : null}
    {menu ? createPortal(<FileMenu x={menu.x} y={menu.y} close={() => setMenu(undefined)}>
      {canOpenLocally ? <button type="button" role="menuitem" onClick={() => void localAction("open")}>{view?.kind === "html" ? "在浏览器中打开" : "用默认应用打开"}</button> : null}
      {canOpenLocally && desktop?.revealPath ? <button type="button" role="menuitem" onClick={() => void localAction("reveal")}>在文件夹中显示</button> : null}
      <button type="button" role="menuitem" onClick={() => void copyPath()}>复制路径</button>
      {!canOpenLocally && view ? <a role="menuitem" href={fileRawUrl(target.key, view.path, true)} download={name} onClick={() => setMenu(undefined)}>下载</a> : null}
    </FileMenu>, document.body) : null}
  </section>;
}

function FileMenu({ x, y, close, children }: { x: number; y: number; close: () => void; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    box.current?.querySelector<HTMLElement>("[role=menuitem]")?.focus();
    const away = (event: PointerEvent) => { if (!box.current?.contains(event.target as Node)) close(); };
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") { event.stopPropagation(); close(); } };
    window.addEventListener("pointerdown", away, true);
    window.addEventListener("keydown", key, true);
    return () => { window.removeEventListener("pointerdown", away, true); window.removeEventListener("keydown", key, true); };
  }, [close]);
  return <div ref={box} className="na-menu na-file-menu" role="menu" aria-label="文件操作" style={{ top: y, left: Math.max(8, x - 185) }}>{children}</div>;
}
