import { CLI_IMAGE_PREFIX, cliImageId, isVideoFileName, mapCliImageLinks, videoExtension } from "../../shared/cli-images";

export { isVideoFileName, videoExtension };

/**
 * Chat messages carry uploads and generated images/videos as Markdown attachment
 * references. The workspace shows media references as thumbnails above the
 * bubble instead of inline filename chips or a separate download link.
 */
export interface MessageImage {
  id: string;
  /** Present for video attachments; omitted for images. */
  kind?: "video";
  /** Authenticated same-origin attachment URL for download. */
  url: string;
  /** Inline preview or playback URL. */
  previewUrl: string;
  /** Only present on an outgoing local bubble; never serialized into the message. */
  localFile?: File;
  /** Name used when the media is saved. */
  name: string;
  alt: string;
}

export interface ParsedMessage {
  /** Message text with inline image and video references removed. */
  text: string;
  images: MessageImage[];
  files?: MessageFile[];
}

export interface MessageFile { name: string; url: string }

// Core appends one standalone link per upload at the end of a user message.
const USER_ATTACHMENT_LINE = /^\[([^\]\n]*)\]\((\/api\/attachments\/[A-Za-z0-9-]+)\)$/;
const IMAGE_EXTENSIONS = new Set(["jpeg", "jpg", "png", "webp", "gif"]);
const IMAGE_MARKDOWN = /!\[([^\]\n]*)\]\(\s*(\/api\/(?:attachments|cli-agents\/images)\/)([A-Za-z0-9-]+)(?:\?[^)\s]*)?(?:\s+(?:"[^"\n]*"|'[^'\n]*'))?\s*\)/g;
const STANDALONE_CLI_IMAGE = /^\s*(?:https?:\/\/[^/\s()]+)?(\/api\/cli-agents\/images\/[0-9a-f-]+)(?:\?ticket=[^\s)]+)?\s*$/;
const ATTACHMENT_LINK = /\[([^\]\n]*)\]\(\s*\/api\/attachments\/([A-Za-z0-9-]+)(?:\?[^)\s]*)?(?:\s+(?:"[^"\n]*"|'[^'\n]*'))?\s*\)/g;
const DOWNLOAD_LABEL = /^(?:下载|下载图片|下载视频|下载原图|保存图片|保存视频|download(?:\s+(?:image|video))?|save(?:\s+(?:image|video))?)$/i;
const FENCE = /^ {0,3}(`{3,}|~{3,})/;
const INDENTED_CODE = /^(?: {4}|\t)/;

function cleanFilename(value: string): string {
  return Array.from(
    value
      .normalize("NFC")
      // oxlint-disable-next-line no-control-regex -- strip control and bidi characters from a filename
      .replace(/[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g, "")
      .replace(/[\\/:*?"<>|]/g, "_")
      .trim()
      .replace(/[. ]+$/g, ""),
  ).slice(0, 160).join("");
}

export function imageExtension(name: string): string | null {
  const extension = /\.([a-z0-9]+)$/i.exec(name.trim())?.[1]?.toLowerCase();
  return extension && IMAGE_EXTENSIONS.has(extension) ? extension : null;
}

export function isImageFileName(name: string): boolean {
  return imageExtension(name) !== null;
}

/** Turn a link label or image alt into a portable download name. Generated
 * images arrive as `生成图片` without an extension; the server follows with the
 * actual header, while the browser download attribute needs a usable suffix. */
export function imageDownloadName(label: string): string {
  const cleaned = cleanFilename(label) || "图片";
  return imageExtension(cleaned) ? cleaned : `${cleaned}.png`;
}

export function videoDownloadName(label: string): string {
  const cleaned = cleanFilename(label) || "视频";
  return videoExtension(cleaned) ? cleaned : `${cleaned}.mp4`;
}

function makeMedia(id: string, label: string, cli: boolean, kind: "image" | "video"): MessageImage {
  if (kind === "video") {
    const alt = label.trim() || "视频";
    const name = videoDownloadName(alt);
    if (cli) {
      const base = CLI_IMAGE_PREFIX + id;
      return { id: base, kind: "video", url: `${base}?download=1&name=${encodeURIComponent(name)}`, previewUrl: `${base}?preview=1`, name, alt };
    }
    const url = `/api/attachments/${id}`;
    return { id, kind: "video", url, previewUrl: `${url}?preview=1`, name, alt };
  }
  const alt = label.trim() || "图片";
  const url = `/api/attachments/${id}`;
  if (cli) {
    const base = CLI_IMAGE_PREFIX + id;
    const name = imageDownloadName(alt);
    return { id: base, url: `${base}?download=1&name=${encodeURIComponent(name)}`, previewUrl: base, name, alt };
  }
  return { id, url, previewUrl: `${url}?preview=1&compact=1`, name: imageDownloadName(alt), alt };
}

/** Original image URL suitable for clipboard copy (full resolution with real image MIME). */
export function imageCopyUrl(image: Pick<MessageImage, "url" | "previewUrl">): string {
  if (image.previewUrl.startsWith(CLI_IMAGE_PREFIX)) return image.previewUrl.split("?")[0];
  if (image.url) return image.url;
  return image.previewUrl;
}

/** Markdown may put inline code beside attachment prose; never turn an example
 * in a code span into a live thumbnail. */
type CollectImage = (id: string, label: string, cli?: boolean, kind?: "image" | "video") => void;

function transformProse(segment: string, collect: CollectImage, seen: Set<string>, includeCli: boolean): string {
  const normalized = includeCli ? mapCliImageLinks(segment, id => CLI_IMAGE_PREFIX + id) : segment;
  let output = normalized.replace(IMAGE_MARKDOWN, (match, label: string, prefix: string, id: string) => {
    const cli = prefix === CLI_IMAGE_PREFIX;
    if (cli && (!includeCli || !cliImageId(prefix + id))) return match;
    collect(id, label, cli, isVideoFileName(label) ? "video" : "image");
    return "";
  });
  output = output.replace(ATTACHMENT_LINK, (match, label: string, id: string) => {
    if (DOWNLOAD_LABEL.test(label.trim()) || seen.has(`/api/attachments/${id}`)) return "";
    if (isImageFileName(label)) {
      collect(id, label, false, "image");
      return "";
    }
    if (isVideoFileName(label)) {
      collect(id, label, false, "video");
      return "";
    }
    return match;
  });
  return output;
}

function transformLine(line: string, collect: CollectImage, seen: Set<string>, includeCli: boolean): string {
  let output = "";
  let cursor = 0;
  while (cursor < line.length) {
    const open = line.indexOf("`", cursor);
    if (open < 0) {
      output += transformProse(line.slice(cursor), collect, seen, includeCli);
      break;
    }
    output += transformProse(line.slice(cursor, open), collect, seen, includeCli);
    let run = 1;
    while (line[open + run] === "`") run++;
    const marker = "`".repeat(run);
    const close = line.indexOf(marker, open + run);
    if (close < 0) {
      output += line.slice(open);
      break;
    }
    output += line.slice(open, close + run);
    cursor = close + run;
  }
  return output;
}

/** Extract image attachments and remove their Markdown from the display text. */
export function parseMessageMedia(value: string, includeCli = false, includeUserFiles = false): ParsedMessage {
  const images: MessageImage[] = [];
  const files: MessageFile[] = [];
  const seen = new Set<string>();
  const collect: CollectImage = (id, label, cli = false, kind = "image") => {
    const url = cli ? CLI_IMAGE_PREFIX + id : `/api/attachments/${id}`;
    if (!seen.has(url)) {
      seen.add(url);
      images.push(makeMedia(id, label, cli, kind));
    }
  };
  const lines: string[] = [];
  let fence: { character: string; length: number } | null = null;
  const sourceLines = value.replace(/\r\n?/g, "\n").split("\n");
  let fileBlockStart = sourceLines.length;
  if (includeUserFiles) {
    while (fileBlockStart > 0 && (!sourceLines[fileBlockStart - 1].trim() || USER_ATTACHMENT_LINE.test(sourceLines[fileBlockStart - 1]))) fileBlockStart--;
  }
  for (const [index, line] of sourceLines.entries()) {
    if (fence) {
      lines.push(line);
      const match = FENCE.exec(line);
      if (match && match[1][0] === fence.character && match[1].length >= fence.length) fence = null;
      continue;
    }
    const match = FENCE.exec(line);
    if (match) {
      fence = { character: match[1][0], length: match[1].length };
      lines.push(line);
      continue;
    }
    if (INDENTED_CODE.test(line)) {
      lines.push(line);
      continue;
    }
    const file = index >= fileBlockStart && USER_ATTACHMENT_LINE.exec(line);
    if (file && !isImageFileName(file[1]) && !isVideoFileName(file[1])) {
      files.push({ name: file[1] || "附件", url: file[2] });
      continue;
    }
    const standalone = includeCli ? STANDALONE_CLI_IMAGE.exec(line) : null;
    const image = standalone && cliImageId(standalone[1]);
    if (image) {
      collect(image, "图片", true);
      continue;
    }
    lines.push(transformLine(line, collect, seen, includeCli));
  }
  const text = lines
    .join("\n")
    .replace(/^[ \t]{0,3}>[ \t]*$/gm, "")
    .replace(/^[ \t]{0,3}(?:[-*+]|\d+[.)])[ \t]*$/gm, "")
    .replace(/^(?:[ \t]*\n)+/, "")
    .replace(/(?:\n[ \t]*)+$/, "")
    .replace(/[ \t]+$/, "")
    .replace(/\n{3,}/g, "\n\n");
  return { text: text.trim() ? text : "", images, ...(includeUserFiles ? { files } : {}) };
}

function stripMarkdownPreview(value: string): string {
  return value
    .replace(/^[ \t]{0,3}(?:`{3,}|~{3,})[^\n]*$/gm, " ")
    .replace(/^[ \t]{0,3}(?:[-*_][ \t]*){3,}$/gm, " ")
    .replace(/^[ \t]{0,3}#{1,6}[ \t]+/gm, "")
    .replace(/^[ \t]{0,3}>+[ \t]?/gm, "")
    .replace(/^[ \t]{0,3}(?:[-*+]|\d+[.)])[ \t]+(?:\[[ xX]\][ \t]+)?/gm, "")
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/`+([^`\n]+)`+/g, "$1")
    .replace(/(\*\*|__|~~)(?=\S)(.+?)(?<=\S)\1/g, "$2")
    .replace(/(^|[\s(（【「『])([*_])(?=\S)([^*\n_]+?)(?<=\S)\2(?=$|[\s.,!?;:，。！？；：)）】」』])/g, "$1$3")
    .replace(/\s+/g, " ")
    .trim();
}

/** One-line preview used by the contact list and quote bar. */
export function messagePreview(value: string): string {
  const { text, images } = parseMessageMedia(value);
  const preview = stripMarkdownPreview(text);
  if (preview) return preview;
  if (!images.length) return "";
  return images.every((item) => item.kind === "video") ? "视频" : "图片";
}

export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** Keep a context menu inside the viewport, flipping above the pointer when
 * there is not enough room below. */
export function imageMenuPosition(
  x: number,
  y: number,
  width: number,
  height: number,
  viewportWidth: number,
  viewportHeight: number,
  margin = 8,
): { left: number; top: number } {
  const left = Math.min(Math.max(margin, x), Math.max(margin, viewportWidth - width - margin));
  const top = y + height + margin > viewportHeight
    ? Math.max(margin, y - height - margin)
    : Math.min(Math.max(margin, y), Math.max(margin, viewportHeight - height - margin));
  return { left, top };
}
