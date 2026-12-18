import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Select } from "../ui";
import { ChevronLeft, ChevronRight, Minus, Plus } from "lucide-react";
import type { PDFDocumentProxy, PDFDocumentLoadingTask, RenderTask } from "pdfjs-dist";
import pdfWorker from "pdfjs-dist/legacy/build/pdf.worker.min.mjs?url";
import { CLI_FILE_MAX_BYTES } from "../../../shared/cli-agents";
import { fileExtension } from "../../../shared/cli-files";
import type { OfficeBlock, OfficeDocument } from "./office-document";
import "./document-preview.css";

function PdfPage({ doc, index, zoom, failed }: { doc: PDFDocumentProxy; index: number; zoom: number; failed: () => void }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    let live = true, task: RenderTask | undefined;
    const element = canvas.current!;
    void doc.getPage(index + 1).then(async page => {
      if (!live) return;
      const { width, height } = page.getViewport({ scale: 1 });
      const scale = Math.min(2000 / width, 4096 / height);
      if (!Number.isFinite(scale) || scale <= 0) throw new Error("页面尺寸无效");
      const viewport = page.getViewport({ scale });
      element.width = Math.ceil(viewport.width);
      element.height = Math.ceil(viewport.height);
      task = page.render({ canvas: element, viewport });
      try { await task.promise; } finally { page.cleanup(); }
    }).catch(() => { if (live) failed(); });
    return () => { live = false; task?.cancel(); };
  }, [doc, index, failed]);
  return <canvas ref={canvas} style={{ width: `${zoom}%` }} aria-label={`第 ${index + 1} 页`}/>;
}

function EmbeddedImage({ image }: { image: Blob }) {
  const [url, setUrl] = useState("");
  useEffect(() => {
    const src = URL.createObjectURL(image);
    setUrl(src);
    return () => URL.revokeObjectURL(src);
  }, [image]);
  return url ? <img src={url} loading="lazy" alt="文档图片"/> : null;
}

function OfficeContent({ blocks, sheet }: { blocks: OfficeBlock[]; sheet: boolean }) {
  if (!blocks.length) return <div className="na-file-state">此页为空</div>;
  return blocks.map((block, i) => {
    if ("image" in block) return <EmbeddedImage key={i} image={block.image}/>;
    if ("text" in block) return block.heading ? <h3 key={i}>{block.text}</h3> : <p key={i}>{block.text}</p>;
    return <table key={i}><tbody>{block.rows.map((row, r) => <tr key={r}>{row.map((value, c) =>
      sheet && (!r || !c) ? <th key={c} scope={r ? "row" : "col"}>{value}</th> : <td key={c}>{value}</td>
    )}</tr>)}</tbody></table>;
  });
}

export default function DocumentPreview({ url, name, pdf, fallback }: { url: string; name: string; pdf: boolean; fallback: ReactNode }) {
  const [document, setDocument] = useState<PDFDocumentProxy | OfficeDocument>();
  const [error, setError] = useState(false);
  const failed = useCallback(() => setError(true), []);
  const [index, setIndex] = useState(0);
  const [zoom, setZoom] = useState(100);
  useEffect(() => {
    const controller = new AbortController();
    let loading: PDFDocumentLoadingTask | undefined, worker: Worker | undefined;
    const stop = () => { worker?.terminate(); clearTimeout(timer); };
    const fail = () => { stop(); if (!controller.signal.aborted) setError(true); };
    let timer: ReturnType<typeof setTimeout> | undefined;
    const load = async () => {
      const response = await fetch(url, { signal: controller.signal, cache: "no-store" });
      if (!response.ok) return fail();
      const bytes = await response.arrayBuffer();
      if (controller.signal.aborted) return;
      if (!bytes.byteLength || bytes.byteLength > CLI_FILE_MAX_BYTES) return fail();
      if (pdf) {
        const pdfjs = await import("pdfjs-dist/legacy/build/pdf.mjs");
        if (controller.signal.aborted) return;
        pdfjs.GlobalWorkerOptions.workerSrc = pdfWorker;
        loading = pdfjs.getDocument({ data: bytes, useWorkerFetch: false, useWasm: false, maxImageSize: 16_777_216 });
        const doc = await loading.promise;
        if (!controller.signal.aborted) setDocument(doc);
      } else {
        worker = new Worker(new URL("./office-worker.ts", import.meta.url), { type: "module" });
        timer = setTimeout(fail, 15_000);
        worker.onerror = fail;
        worker.onmessageerror = fail;
        worker.onmessage = (event: MessageEvent<OfficeDocument | null>) => {
          stop();
          if (!controller.signal.aborted && event.data) setDocument(event.data);
          else fail();
        };
        worker.postMessage({ bytes, extension: fileExtension(name) }, [bytes]);
      }
    };
    void load().catch(fail);
    return () => { controller.abort(); stop(); void loading?.destroy(); };
  }, [url, name, pdf]);

  if (error) return fallback;
  if (!document) return <div className="na-file-state" role="status">正在读取…</div>;
  const office = "pages" in document ? document : undefined;
  const count = "numPages" in document ? document.numPages : document.pages.length;
  const sheet = office?.kind === "sheets";
  return <section className="document-preview" data-kind={office?.kind ?? "pdf"} aria-label={name}>
    {(pdf || count > 1 || sheet || office?.truncated) && <div className="document-nav">
      {count > 1 && <button type="button" aria-label="上一页" disabled={!index} onClick={() => setIndex(index - 1)}><ChevronLeft size={16}/></button>}
      {sheet ? <Select aria-label="工作表" value={String(index)} onChange={value => setIndex(Number(value))}
        options={office.pages.map((page, i) => ({ value: String(i), label: page.title }))}/> : (pdf || count > 1) && <span aria-live="polite">{index + 1} / {count}</span>}
      {count > 1 && <button type="button" aria-label="下一页" disabled={index + 1 >= count} onClick={() => setIndex(index + 1)}><ChevronRight size={16}/></button>}
      {pdf && <><button type="button" aria-label="缩小" disabled={zoom <= 50} onClick={() => setZoom(zoom - 25)}><Minus size={15}/></button>
        <span>{zoom}%</span><button type="button" aria-label="放大" disabled={zoom >= 300} onClick={() => setZoom(zoom + 25)}><Plus size={15}/></button></>}
      {office?.truncated && <span>部分内容</span>}
    </div>}
    <div className="document-page" key={index} tabIndex={0}>
      {"pages" in document ? <OfficeContent blocks={document.pages[index].blocks} sheet={sheet}/> :
        <PdfPage doc={document} index={index} zoom={zoom} failed={failed}/>}
    </div>
  </section>;
}
