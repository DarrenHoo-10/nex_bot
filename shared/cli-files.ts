// File references in NexAgent replies and the file viewer's contract.
// An agent names a file as a Markdown link, inline code or plain text, with an
// optional line: `src/a.ts:42`, `src/a.ts:42:7`, `src/a.ts#L42-L50`,
// `file:///C:/x/a.ts`. Clients turn these into links that open the viewer;
// Core reads the file from the session's computer.
import { chatFileFormat, type FileSyntaxSpan } from "./chat-file-formats.ts";

export interface FileRef {
  /** as written (relative to the session folder, absolute, or `~/…`), without line or URL decoration */
  path: string;
  line?: number;
  endLine?: number;
  column?: number;
}

export type CliFileKind = "text" | "markdown" | "html" | "image" | "video" | "audio" | "pdf" | "binary";

/** What `GET /api/cli-agents/file` answers. `content` is set for text, Markdown, HTML and SVG. */
export interface CliFileView {
  /** the resolved absolute path on the computer */
  path: string;
  name: string;
  kind: CliFileKind;
  size: number;
  updatedAt: number;
  truncated: boolean;
  content?: string;
  format?: string;
  highlights?: FileSyntaxSpan[];
  /** True when Core runs on the same computer and can stream media directly without the 8 MB RPC cap. */
  streamable?: boolean;
}

/** The most of a text file the viewer shows. */
export const CLI_FILE_VIEW_BYTES = 2 * 1024 * 1024;
/** Larger texts show without syntax colours. */
export const CLI_FILE_HIGHLIGHT_CHARS = 200_000;

const MIME: Record<string, string> = {
  html: "text/html", htm: "text/html", xhtml: "application/xhtml+xml",
  css: "text/css", js: "text/javascript", mjs: "text/javascript", cjs: "text/javascript", jsx: "text/javascript",
  json: "application/json", map: "application/json", webmanifest: "application/manifest+json",
  xml: "application/xml", svg: "image/svg+xml", txt: "text/plain", md: "text/plain", csv: "text/csv",
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", avif: "image/avif",
  bmp: "image/bmp", ico: "image/x-icon",
  woff: "font/woff", woff2: "font/woff2", ttf: "font/ttf", otf: "font/otf",
  mp4: "video/mp4", m4v: "video/mp4", webm: "video/webm", mov: "video/quicktime",
  mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg", m4a: "audio/mp4",
  wasm: "application/wasm", pdf: "application/pdf",
};
const TEXT_MIME = /^(?:text\/|application\/(?:json|xml|xhtml\+xml|manifest\+json)|image\/svg\+xml)/;
const IMAGE = new Set(["png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "ico", "svg"]);
const VIDEO = new Set(["mp4", "m4v", "webm", "mov"]);
const AUDIO = new Set(["mp3", "wav", "ogg", "m4a"]);
const MARKDOWN = new Set(["md", "markdown", "mdown", "mkd", "mdx"]);
const HTML = new Set(["html", "htm", "xhtml"]);
/** Files worth linking that the text catalog does not list. */
const OFFICE = new Set(["docx", "xlsx", "pptx", "doc", "xls", "ppt"]);
const OTHER = new Set([...IMAGE, ...VIDEO, ...AUDIO, "pdf", ...OFFICE, "zip", "woff", "woff2", "ttf", "otf", "wasm"]);

export function isOfficeFile(name: string): boolean {
  return OFFICE.has(fileExtension(name));
}

export function hasRenderedSource(kind: CliFileKind, name: string): boolean {
  return kind === "html" || kind === "markdown" || (kind === "image" && fileExtension(name) === "svg");
}

export function canPreviewFile(name: string): boolean {
  const kind = fileKind(name);
  return kind === "text" ? !!chatFileFormat(name) : kind !== "binary" || isOfficeFile(name);
}

export function fileExtension(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? "";
  const dot = base.lastIndexOf(".");
  return dot > 0 || (dot === 0 && base.length > 1 && base.indexOf(".", 1) > 0) ? base.slice(dot + 1).toLowerCase() : "";
}

export function fileName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

/** The content type a page preview serves the file with. */
export function fileMime(name: string): string {
  const mime = MIME[fileExtension(name)] ?? "application/octet-stream";
  return TEXT_MIME.test(mime) ? `${mime}; charset=utf-8` : mime;
}

/** How the viewer shows a file, by name; `binary` text is decided after reading. */
export function fileKind(name: string): CliFileKind {
  const extension = fileExtension(name);
  if (HTML.has(extension)) return "html";
  if (MARKDOWN.has(extension)) return "markdown";
  if (IMAGE.has(extension)) return "image";
  if (VIDEO.has(extension)) return "video";
  if (AUDIO.has(extension)) return "audio";
  if (extension === "pdf") return "pdf";
  if (OTHER.has(extension)) return "binary";
  return "text";
}

/** A name the viewer can do something with: a known text format or a known media/document type. */
export function isLinkableFile(path: string): boolean {
  return !!chatFileFormat(path) || OTHER.has(fileExtension(path)) || HTML.has(fileExtension(path)) || MARKDOWN.has(fileExtension(path));
}

const SCHEME = /^[a-z][a-z0-9+.-]+:/i;
const DRIVE = /^[a-z]:[\\/]/i;
const HASH_LINE = /#L(\d{1,7})(?:C\d{1,5})?(?:-L?(\d{1,7})(?:C\d{1,5})?)?$/;
const COLON_LINE = /:(\d{1,7})(?::(\d{1,5}))?(?:-(\d{1,7}))?$/;

function decode(value: string): string {
  try { return decodeURI(value); } catch { return value; }
}

/** The file a link target, inline code or path text names, or undefined when it is something else
 * (a web address, a sentence, a version number). `loose` (link targets) accepts any file name with
 * an extension; otherwise the name must be a known format. */
export function parseFileRef(raw: string, options: { loose?: boolean } = {}): FileRef | undefined {
  let value = raw.trim().replace(/^<(.+)>$/, "$1");
  // eslint-disable-next-line no-control-regex
  if (!value || value.length > 1024 || /[\u0000-\u001f\u007f]/.test(value)) return undefined;
  if (/^file:\/\//i.test(value)) {
    value = decode(value.slice(7));
    // file:///C:/x → C:/x; file:///home/x → /home/x; file://host/share is a network path
    if (/^\/[a-z]:[\\/]/i.test(value)) value = value.slice(1);
    else if (!value.startsWith("/")) return undefined;
  }
  if (/^[\\/]{2}/.test(value) || value.startsWith("#") || value.startsWith("?")) return undefined;
  let line: number | undefined, endLine: number | undefined, column: number | undefined;
  const hash = HASH_LINE.exec(value);
  if (hash) {
    line = Number(hash[1]);
    if (hash[2]) endLine = Number(hash[2]);
    value = value.slice(0, hash.index);
  } else {
    const colon = COLON_LINE.exec(value);
    if (colon && colon.index > 0 && !/^[a-z]$/i.test(value.slice(0, colon.index))) {
      line = Number(colon[1]);
      if (colon[2]) column = Number(colon[2]);
      if (colon[3]) endLine = Number(colon[3]);
      value = value.slice(0, colon.index);
    }
  }
  value = value.replace(/[?#].*$/, "");
  if (options.loose && /%[0-9a-f]{2}/i.test(value)) value = decode(value);
  if (!value || /^\s|\s$/.test(value) || value.endsWith("/") || value.endsWith("\\")) return undefined;
  if (SCHEME.test(value) && !DRIVE.test(value)) return undefined;
  // `git add src/a.ts` in inline code is a command, not a file; absolute paths may contain spaces
  if (!options.loose && /\s/.test(value) && !isAbsolute(value)) return undefined;
  const name = fileName(value);
  if (!name || name === "." || name === "..") return undefined;
  // A link target may name any file with an extension inside a folder; `example.com` alone is a site.
  if (!(isLinkableFile(value) || (options.loose && /[\\/]/.test(value) && !!fileExtension(name)))) return undefined;
  if (!isAbsolute(value) && DOMAIN.test(value.split(/[\\/]/)[0]!) && /[\\/]/.test(value)) return undefined;
  if (line !== undefined && line < 1) return undefined;
  return { path: value, ...(line ? { line } : {}), ...(endLine && line && endLine >= line ? { endLine } : {}), ...(column ? { column } : {}) };
}

// A path in running text needs a folder separator and a known extension, so
// sentences, version numbers and domain names are left alone.
// Segments are ASCII so a path glued to Chinese text ("已更新src/a.ts和…") starts and ends at the path.
const TEXT_PATH = /(?<![A-Za-z0-9_/\\.~@:-])((?:~|\.{1,2}|[A-Za-z]:)?[\\/]?(?:[A-Za-z0-9_.@+-]+[\\/])+[A-Za-z0-9_.@+-]*\.[A-Za-z0-9]{1,12})((?::\d{1,7}(?::\d{1,5})?(?:-\d{1,7})?)|(?:#L\d{1,7}(?:-L?\d{1,7})?))?(?![A-Za-z0-9_/\\])/g;
const DOMAIN = /^(?:[a-z0-9-]+\.)+[a-z]{2,}$/i;

export interface TextFileMatch { start: number; end: number; text: string; ref: FileRef }

/** File paths written as plain text, in order. */
export function findFileRefs(text: string): TextFileMatch[] {
  const found: TextFileMatch[] = [];
  for (const match of text.matchAll(TEXT_PATH)) {
    let raw = match[0];
    // a sentence's full stop after the extension is not part of the name
    while (/[.]$/.test(raw)) raw = raw.slice(0, -1);
    const ref = parseFileRef(raw);
    // github.com/x/y.ts is a web address without its scheme
    if (ref && /[\\/]/.test(ref.path) && !DOMAIN.test(ref.path.split(/[\\/]/)[0]!)) found.push({ start: match.index, end: match.index + raw.length, text: raw, ref });
  }
  return found;
}

function isAbsolute(path: string): boolean {
  return path.startsWith("/") || DRIVE.test(path) || path.startsWith("~/") || path.startsWith("~\\");
}

/** `ref` resolved against `base` (a folder); absolute and `~` paths stay as they are. */
export function resolveFileRef(base: string | undefined, path: string): string {
  if (!base || isAbsolute(path)) return path;
  const windows = DRIVE.test(base) || base.includes("\\");
  const separator = windows ? "\\" : "/";
  const parts = base.split(/[\\/]/);
  const root = isAbsolute(base) || base === "~" || /^[A-Za-z]:$/.test(base) ? 1 : 0;
  if (parts.length > 1 && parts.at(-1) === "") parts.pop();
  for (const part of path.split(/[\\/]/)) {
    if (!part || part === ".") continue;
    if (part === "..") {
      if (parts.length > root && parts.at(-1) !== "..") parts.pop();
      else if (!root) parts.push(part);
      continue;
    }
    parts.push(part);
  }
  return parts.join(separator) || separator;
}

/** The folder that contains `path`. */
export function fileFolder(path: string): string {
  const index = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return index > 0 ? path.slice(0, index) : index === 0 ? path.slice(0, 1) : "";
}

/** `path` relative to `folder` when it lies inside it (case-insensitive for Windows paths). */
export function relativeInside(folder: string, path: string): string | undefined {
  if (!folder) return undefined;
  const windows = DRIVE.test(folder);
  const norm = (value: string) => {
    const unified = value.replace(/\\/g, "/").replace(/\/+$/, "");
    return windows ? unified.toLowerCase() : unified;
  };
  const base = norm(folder), target = norm(path);
  if (target === base) return "";
  if (!target.startsWith(base + "/")) return undefined;
  return path.replace(/\\/g, "/").slice(base.length + 1);
}
