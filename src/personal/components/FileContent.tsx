import { lazy, Suspense, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type Ref } from "react";
import type { CliFileView, FileRef } from "../../../shared/cli-files";
import { isOfficeFile } from "../../../shared/cli-files";
import { HTML_PREVIEW_LIMIT } from "../../../shared/html-preview";
import { HtmlPreview } from "./HtmlPreview";
import { desktop } from "../api";
import type { OpenFileHandler } from "../AgentDesktop";
import "../cli-agents/file-tab.css";

const RichText = lazy(() => import("../AgentDesktop").then(module => ({ default: module.RichText })));
const DocumentPreview = lazy(() => import("./DocumentPreview"));

export type ChatPreviewTarget = FileRef & { attachmentId?: string };
export type FileMode = "view" | "source";
type DisplayFile = Pick<CliFileView, "kind" | "name" | "content" | "highlights" | "truncated">;

export function FileDownload({ url, name, children, closeMenu }: { url: string; name: string; children?: ReactNode; closeMenu?: () => void }) {
  return <a href={url} download={name} role={closeMenu ? "menuitem" : undefined} title="下载" aria-label={`下载 ${name}`} onClick={event => {
    closeMenu?.();
    if (!desktop?.downloadAttachment) return;
    event.preventDefault();
    void desktop.downloadAttachment(url, name).catch(() => window.dispatchEvent(new CustomEvent("nex-download-error")));
  }}>{children ?? "下载"}</a>;
}

export function FileModeSwitch({ mode, change }: { mode: FileMode; change: (mode: FileMode) => void }) {
  return <span className="na-file-mode" role="group" aria-label="显示方式">
    <button type="button" aria-pressed={mode === "view"} onClick={() => change("view")}>预览</button>
    <button type="button" aria-pressed={mode === "source"} onClick={() => change("source")}>源码</button>
  </span>;
}

function highlighted(text: string, spans: DisplayFile["highlights"]): ReactNode {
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

function FileSource({ file, line, endLine, sourceRef }: Pick<ContentProps, "file" | "line" | "endLine" | "sourceRef">) {
  const box = useRef<HTMLDivElement>(null);
  const content = file.content ?? "";
  const count = useMemo(() => (content.match(/\n/g)?.length ?? 0) + 1, [content]);
  const gutter = useMemo(() => count <= 100_000 ? Array.from({ length: count }, (_, i) => i + 1).join("\n") : "", [count]);
  const body = useMemo(() => highlighted(content, file.highlights), [content, file.highlights]);
  const target = line && line <= count ? line : undefined;
  useLayoutEffect(() => {
    const element = box.current, mark = element?.querySelector<HTMLElement>(".na-file-hit");
    if (element && mark) element.scrollTop = Math.max(0, mark.offsetTop - element.clientHeight / 3);
  }, [target, content]);
  return <div className="na-file-code" ref={box} tabIndex={0}>
    <div className="na-file-lines">
      {gutter && <div className="na-file-gutter" aria-hidden="true">{gutter}</div>}
      <pre className="na-file-source" ref={sourceRef}><code>{body}</code></pre>
      {target ? <div className="na-file-hit" style={{ top: `calc(${target - 1} * var(--na-file-lh))`, height: `calc(${Math.max(1, Math.min(endLine ?? target, count) - target + 1)} * var(--na-file-lh))` }}/> : null}
    </div>
  </div>;
}

interface ContentProps {
  file: DisplayFile;
  rawUrl?: string;
  mode: FileMode;
  line?: number;
  endLine?: number;
  sourceRef?: Ref<HTMLPreElement>;
  onOpenFile?: OpenFileHandler;
  onPreviewFile?: (target: ChatPreviewTarget) => void;
  page?: ReactNode;
  fallback: ReactNode;
}

export function FileContent({ file, rawUrl, mode, line, endLine, sourceRef, onOpenFile, onPreviewFile, page, fallback }: ContentProps) {
  const { kind, name, content = "" } = file;
  const [failed, setFailed] = useState<string>();
  if (kind === "html" && mode === "view") {
    if (page) return page;
    if (file.truncated || content.length > HTML_PREVIEW_LIMIT) return <div className="na-file-state">页面过大，请查看源码或下载</div>;
    return <div className="na-file-html"><HtmlPreview source={content} complete pending={false}/></div>;
  }
  if (kind === "markdown" && mode === "view") {
    return <div className="na-file-markdown"><Suspense fallback={<pre>{content}</pre>}>
      <RichText value={content} onOpenFile={onOpenFile} onPreviewFile={onPreviewFile}/>
    </Suspense></div>;
  }
  if (kind === "text" || kind === "markdown" || kind === "html" || (kind === "image" && mode === "source" && file.content)) {
    return <FileSource file={file} line={line} endLine={endLine} sourceRef={sourceRef}/>;
  }
  if (!rawUrl || failed === rawUrl) return fallback;
  if (kind === "pdf" || (kind === "binary" && isOfficeFile(name))) {
    return <Suspense fallback={<div className="na-file-state" role="status">正在读取…</div>}>
      <DocumentPreview key={rawUrl} url={rawUrl} name={name} pdf={kind === "pdf"} fallback={fallback}/>
    </Suspense>;
  }
  const media = { src: rawUrl, onError: () => setFailed(rawUrl) };
  if (kind === "binary") return fallback;
  return <div className="na-file-media">
    {kind === "image" ? <img {...media} alt={name}/> : kind === "video" ? <video {...media} controls playsInline/> : <audio {...media} controls/>}
  </div>;
}
