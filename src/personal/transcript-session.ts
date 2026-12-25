import type { RecordRow } from "./api";

/** Distance (px) scrolled above the bottom before offering the floating "回到底部" pill. */
export const SCROLL_TO_BOTTOM_THRESHOLD = 480;
/** Hysteresis hide distance (px) so the pill does not flicker right at the threshold. */
export const SCROLL_TO_BOTTOM_HIDE_THRESHOLD = 200;

export interface UnreadJumpTarget {
  kind: "message" | "topic";
  id: string;
}

/**
 * Resolve the earliest unread target in a rendered transcript timeline.
 *
 * - For the main chat (`messages` already interleaved with `kind === "finance-topic"`
 *   cards in chronological order), returns whichever comes first: an unread main
 *   message (`seq > readSeq`, non-user, non-stock-history) or an unread topic card
 *   (`unread > 0`).
 * - For a sub-conversation (topic) view, returns the earliest unread message.
 * - Requires a positive unread count snapshot (captured before markRead) so chats
 *   without unread messages always open at the bottom.
 */
export function findUnreadJumpTarget({
  messages,
  readSeq,
  mainUnreadCount,
  topicUnreadCount = 0,
}: {
  messages: readonly RecordRow[];
  readSeq: number;
  mainUnreadCount: number;
  topicUnreadCount?: number;
}): UnreadJumpTarget | null {
  if (mainUnreadCount <= 0 && topicUnreadCount <= 0) return null;
  for (const row of messages) {
    if (row.kind === "finance-topic") {
      if (topicUnreadCount > 0 && Number(row.unread ?? 0) > 0) {
        const id = String(row.id ?? "");
        if (id) return { kind: "topic", id };
      }
      continue;
    }
    if (mainUnreadCount <= 0) continue;
    const seq = Number(row.seq ?? 0);
    const sourceKey = String(row.source_key ?? "");
    if (seq > readSeq && row.role !== "user" && !sourceKey.startsWith("stock-history:")) {
      const id = String(row.id ?? "");
      if (id) return { kind: "message", id };
    }
  }
  return null;
}

/** Whether the floating "回到底部" control should be shown for the current scroll state. */
export function shouldShowScrollToBottom({
  following,
  distanceFromBottom,
  hasMessages,
  focused = false,
  currentlyShowing = false,
}: {
  following: boolean;
  distanceFromBottom: number;
  hasMessages: boolean;
  focused?: boolean;
  currentlyShowing?: boolean;
}): boolean {
  if (!hasMessages) return false;
  if (focused) return true;
  if (following) return false;
  const threshold = currentlyShowing ? SCROLL_TO_BOTTOM_HIDE_THRESHOLD : SCROLL_TO_BOTTOM_THRESHOLD;
  return distanceFromBottom >= threshold;
}

/** A local row shown until the server copy of this send arrives. */
export function optimisticOutgoing(clientId: string, content: string, createdAt = Date.now()): RecordRow {
  return { id: `optimistic:${clientId}`, role: "user", kind: "message", content, created_at: createdAt, seq: 0 };
}

/** The receipt replaces data, not the already visible message element. */
export function transcriptMessageKey(message: RecordRow): string {
  const source = String(message.source_key ?? "");
  return message.role === "user" && (source.startsWith("agent-input:") || source.startsWith("job-input:"))
    ? `optimistic:${source.slice(source.lastIndexOf(":") + 1)}`
    : String(message.id);
}

function sameRecordRow(a: RecordRow, b: RecordRow): boolean {
  if (a === b) return true;
  if (
    a.id !== b.id ||
    a.seq !== b.seq ||
    a.role !== b.role ||
    a.kind !== b.kind ||
    a.content !== b.content ||
    a.stream_progress !== b.stream_progress ||
    a.updated_at !== b.updated_at ||
    a.input_status !== b.input_status ||
    a.job_state !== b.job_state ||
    a.task_id !== b.task_id ||
    JSON.stringify(a.split) !== JSON.stringify(b.split)
  ) {
    return false;
  }
  const aSteps = Array.isArray(a.tool_steps) ? a.tool_steps : null;
  const bSteps = Array.isArray(b.tool_steps) ? b.tool_steps : null;
  if ((aSteps?.length ?? 0) !== (bSteps?.length ?? 0)) return false;
  if (aSteps && bSteps) {
    for (let i = 0; i < aSteps.length; i++) {
      const s1 = aSteps[i] as Record<string, unknown>;
      const s2 = bSteps[i] as Record<string, unknown>;
      if (s1?.id !== s2?.id || s1?.status !== s2?.status || s1?.summary !== s2?.summary) return false;
    }
  }
  return a.secret === b.secret && a.todo === b.todo && a.todos === b.todos;
}

/**
 * Keep unsent local rows when a refetch replaces the list. The server copy is
 * the row whose source key ends with this send's client id (attachment links
 * can change the text). Text is only a fallback when the row has no key, so a
 * second send of the same sentence stays visible.
 * Reuses unchanged row references and returns `shown` when nothing changed.
 */
export function withPendingOptimistic(server: readonly RecordRow[], shown: readonly RecordRow[]): RecordRow[] {
  const shownById = new Map(shown.map((row) => [String(row.id ?? ""), row]));
  const reusedServer = server.map((row) => {
    const prev = shownById.get(String(row.id ?? ""));
    return prev && sameRecordRow(prev, row) ? prev : row;
  });
  const pending = shown.filter((message) => {
    const id = String(message.id ?? "");
    if (!id.startsWith("optimistic:")) return false;
    const clientId = id.slice("optimistic:".length);
    return !server.some((row) => {
      if (row.role !== message.role) return false;
      const key = row.source_key == null ? "" : String(row.source_key);
      if (key.endsWith(`:${clientId}`)) return true;
      return key === "" && String(row.content) === String(message.content);
    });
  });
  const next = [...reusedServer, ...pending];
  if (next.length === shown.length && next.every((row, i) => row === shown[i])) {
    return shown as RecordRow[];
  }
  return next;
}

/**
 * A live bubble whose text is already the committed assistant row would vanish
 * again when the worker drops it. Keep the committed row only.
 * When `completedTaskIds` is provided, any terminal task that already has a
 * committed assistant message also drops its live bubble (preventing double
 * bubbles on multi-tool replies whose final text differs from streamed text).
 */
export function withoutCommittedStreaming<T extends { taskId: string; text: string }>(
  messages: readonly RecordRow[],
  streaming: readonly T[],
  completedTaskIds?: ReadonlySet<string>,
): T[] {
  return streaming.filter((item) => {
    if (!item.text) return false;
    const trimmed = item.text.trim();
    return !messages.some((message) => {
      if (message.role !== "assistant" || String(message.task_id ?? "") !== item.taskId) return false;
      if (completedTaskIds?.has(item.taskId)) return true;
      const content = String(message.content ?? "");
      return content === item.text || (trimmed !== "" && content.trim() === trimmed);
    });
  });
}

interface ClipboardFileItem {
  kind: string;
  type: string;
  getAsFile(): File | null;
  webkitGetAsEntry?: () => { isDirectory?: boolean } | null;
}

/** Image files from a paste. Text-only clipboards return an empty list. */
export function imageFilesFromClipboard(clipboardData: { items?: ArrayLike<ClipboardFileItem> | null; files?: ArrayLike<File> | null } | null): File[] {
  if (!clipboardData) return [];
  const fromItems = imageFilesFromItems(clipboardData.items);
  if (fromItems.length) return fromItems;
  const files = clipboardData.files;
  if (!files?.length) return [];
  const images: File[] = [];
  for (let index = 0; index < files.length; index += 1) {
    const named = namedImageFile(files[index], files[index].type);
    if (named) images.push(named);
  }
  return images;
}

const IMAGE_EXT_MIME: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  webp: "image/webp",
  gif: "image/gif",
};

const VIDEO_EXT_MIME: Record<string, string> = {
  mp4: "video/mp4",
  m4v: "video/mp4",
  webm: "video/webm",
  mov: "video/quicktime",
};

function inferImageMime(name: string): string {
  const match = /\.([a-z0-9]+)$/i.exec(name.trim());
  return match ? (IMAGE_EXT_MIME[match[1]!.toLowerCase()] ?? "") : "";
}

function inferVideoMime(name: string): string {
  const match = /\.([a-z0-9]+)$/i.exec(name.trim());
  return match ? (VIDEO_EXT_MIME[match[1]!.toLowerCase()] ?? "") : "";
}

/** All pasted files (images, videos, documents, archives, etc.), skipping directories. Text-only clipboards return an empty list. */
export function filesFromClipboard(clipboardData: { items?: ArrayLike<ClipboardFileItem> | null; files?: ArrayLike<File> | null } | null): File[] {
  if (!clipboardData) return [];
  const items = clipboardData.items;
  if (items?.length) {
    const fromItems: File[] = [];
    let sawDirectory = false;
    for (let index = 0; index < items.length; index += 1) {
      const item = items[index];
      if (item.kind !== "file") continue;
      if (item.webkitGetAsEntry?.()?.isDirectory) {
        sawDirectory = true;
        continue;
      }
      const file = item.getAsFile();
      if (!file) continue;
      fromItems.push(namedClipboardFile(file, item.type));
    }
    if (fromItems.length || sawDirectory) return fromItems;
  }
  const files = clipboardData.files;
  if (!files?.length) return [];
  const pasted: File[] = [];
  for (let index = 0; index < files.length; index += 1) {
    pasted.push(namedClipboardFile(files[index], files[index].type));
  }
  return pasted;
}

const CLIPBOARD_MIME_EXT: Record<string, string> = {
  "application/pdf": "pdf",
  "text/plain": "txt",
  "text/markdown": "md",
  "text/csv": "csv",
  "text/html": "html",
  "application/json": "json",
  "application/xml": "xml",
  "text/xml": "xml",
  "application/zip": "zip",
  "application/x-zip-compressed": "zip",
  "application/vnd.rar": "rar",
  "application/x-7z-compressed": "7z",
  "application/x-tar": "tar",
  "application/gzip": "gz",
  "application/x-bzip2": "bz2",
  "application/x-xz": "xz",
  "application/msword": "doc",
  "application/vnd.openxmlformats-officedocument.wordprocessingml.document": "docx",
  "application/vnd.ms-excel": "xls",
  "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet": "xlsx",
  "application/vnd.ms-powerpoint": "ppt",
  "application/vnd.openxmlformats-officedocument.presentationml.presentation": "pptx",
};

function namedClipboardFile(file: File, itemType: string): File {
  const media = namedMediaFile(file, itemType);
  if (media) return media;
  const rawMime = file.type || itemType || "";
  const normalized = rawMime.split(";", 1)[0]!.trim().toLowerCase();
  const ext = normalized ? CLIPBOARD_MIME_EXT[normalized] : undefined;
  const name = file.name.trim() || (ext ? `粘贴的文件.${ext}` : "粘贴的文件");
  if (file.name === name && file.type === rawMime) return file;
  return new File([file], name, { type: rawMime, lastModified: file.lastModified });
}

/** Image or video files from a paste. Text-only clipboards return an empty list. */
export function mediaFilesFromClipboard(clipboardData: { items?: ArrayLike<ClipboardFileItem> | null; files?: ArrayLike<File> | null } | null): File[] {
  if (!clipboardData) return [];
  const fromItems = mediaFilesFromItems(clipboardData.items);
  if (fromItems.length) return fromItems;
  const files = clipboardData.files;
  if (!files?.length) return [];
  const media: File[] = [];
  for (let index = 0; index < files.length; index += 1) {
    const named = namedMediaFile(files[index], files[index].type);
    if (named) media.push(named);
  }
  return media;
}

function mediaFilesFromItems(items: ArrayLike<ClipboardFileItem> | null | undefined): File[] {
  if (!items?.length) return [];
  const media: File[] = [];
  for (let index = 0; index < items.length; index += 1) {
    const item = items[index];
    if (item.kind !== "file") continue;
    if (item.type && !item.type.startsWith("image/") && !item.type.startsWith("video/")) continue;
    const file = item.getAsFile();
    if (!file) continue;
    const named = namedMediaFile(file, item.type);
    if (named) media.push(named);
  }
  return media;
}

function namedMediaFile(file: File, itemType: string): File | null {
  const image = namedImageFile(file, itemType);
  if (image) return image;
  const mime = file.type || itemType || inferVideoMime(file.name);
  if (!mime.startsWith("video/")) return null;
  const normalized = mime.split(";", 1)[0]!.trim().toLowerCase();
  const extension = normalized === "video/webm" ? "webm" : normalized === "video/quicktime" ? "mov" : "mp4";
  const name = file.name.trim() || `视频.${extension}`;
  if (file.name === name && file.type === mime) return file;
  return new File([file], name, { type: mime, lastModified: file.lastModified });
}

function imageFilesFromItems(items: ArrayLike<ClipboardFileItem> | null | undefined): File[] {
  if (!items?.length) return [];
  const images: File[] = [];
  for (let index = 0; index < items.length; index += 1) {
    const item = items[index];
    if (item.kind !== "file") continue;
    if (item.type && !item.type.startsWith("image/")) continue;
    const file = item.getAsFile();
    if (!file) continue;
    const named = namedImageFile(file, item.type);
    if (named) images.push(named);
  }
  return images;
}

function namedImageFile(file: File, itemType: string): File | null {
  const mime = file.type || itemType || inferImageMime(file.name);
  if (!mime.startsWith("image/")) return null;
  const extension = mime === "image/jpeg" || mime === "image/jpg" ? "jpg" : (mime.slice("image/".length).replace(/[^a-z0-9]+/gi, "") || "png");
  const name = file.name.trim() || `截图.${extension}`;
  if (file.name === name && file.type === mime) return file;
  return new File([file], name, { type: mime, lastModified: file.lastModified });
}
