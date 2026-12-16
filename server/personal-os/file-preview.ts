import { closeSync, existsSync, fstatSync, openSync, readSync, realpathSync, statSync } from "node:fs";
import path from "node:path";
import { chatFileFormat } from "../../shared/chat-file-formats.ts";
import { CLI_FILE_MAX_BYTES } from "../../shared/cli-agents.ts";
import { CLI_FILE_HIGHLIGHT_CHARS, CLI_FILE_VIEW_BYTES, fileKind, hasRenderedSource, type CliFileKind } from "../../shared/cli-files.ts";
import type { ChatFiles } from "./chat-files.ts";
import { highlightFileSource } from "./file-syntax.ts";
import { IdentityError } from "./identity-provider.ts";
import { type CoreStore, hash, text } from "./store.ts";

export function decodeText(bytes: Buffer, partial: boolean): string {
  // Windows tools commonly write PowerShell scripts, CSV and .reg files in UTF-16.
  const bom = bytes.length >= 2 ? bytes.readUInt16BE(0) : 0;
  const encoding = bom === 0xfffe ? "utf-16le" : bom === 0xfeff ? "utf-16be" : "utf-8";
  // Preserve UTF-8 BOMs and the existing replacement behavior for malformed bytes.
  return new TextDecoder(encoding, { ignoreBOM: encoding === "utf-8" }).decode(bytes, { stream: partial });
}

function inside(base: string, file: string) {
  const relative = path.relative(base, file);
  return !!relative && relative !== ".." && !relative.startsWith(".." + path.sep) && !path.isAbsolute(relative);
}

function sharedFile(root: string | undefined, target: string, mode: "raw" | "text" | "metadata") {
  if (!root || !existsSync(root)) return;
  const base = realpathSync(root);
  const candidate = path.resolve(base, target);
  if (!inside(base, candidate) || !existsSync(candidate)) return;
  const file = realpathSync(candidate);
  if (!inside(base, file) || !statSync(file).isFile()) return;
  const fd = openSync(file, "r");
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile()) return;
    if (mode === "raw" && stat.size > CLI_FILE_MAX_BYTES) throw new IdentityError(413, "文件超过 8 MB，请在电脑上打开");
    const length = mode === "raw" ? stat.size : mode === "text" ? Math.min(stat.size, CLI_FILE_VIEW_BYTES) : 0;
    const bytes = Buffer.alloc(length);
    for (let offset = 0; offset < length;) {
      const read = readSync(fd, bytes, offset, length - offset, offset);
      if (!read) throw new IdentityError(409, "文件已变化，请重新打开");
      offset += read;
    }
    return { origin: file, bytes, size: stat.size, updatedAt: stat.mtimeMs };
  } finally { closeSync(fd); }
}

/** Historical device.read results are snapshots, never authority to fetch the original. */
export function sharedFileBytes(root: string | undefined, target: string) {
  const file = sharedFile(root, target, "raw");
  if (!file) throw new IdentityError(404, "共享目录中找不到该文件");
  return { name: path.win32.basename(target), bytes: file.bytes };
}

/** Validates a local shared media file without reading it into memory, for Range streaming. */
export function sharedFileMedia(root: string | undefined, target: string) {
  const file = sharedFile(root, target, "metadata");
  if (!file) throw new IdentityError(404, "共享目录中找不到该文件");
  const name = path.win32.basename(target);
  return { name, origin: file.origin, size: file.size, kind: fileKind(name) };
}

function snapshot(store: CoreStore, target: string, bot: string | null) {
  const calls = store.all(`SELECT arguments_json,result_json,target_id,created_at FROM tool_calls
    WHERE tool_name='device.read' AND status='succeeded' AND retention_stage=0 AND (? IS NULL OR bot_id=?)
      AND bot_id NOT IN (SELECT id FROM bots WHERE status='deleted')
      AND NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=tool_calls.task_id)
      AND NOT EXISTS (SELECT 1 FROM group_task_origins g WHERE g.task_id=tool_calls.task_id AND g.execution=1)
    ORDER BY created_at DESC LIMIT 30`, bot, bot);
  const matches = calls.flatMap(call => {
    try {
      const name: unknown = JSON.parse(String(call.arguments_json)).path;
      if (typeof name !== "string" || (name !== target && path.win32.basename(name) !== target)) return [];
      const result = JSON.parse(String(call.result_json));
      const raw = String(result?.content ?? result?.text ?? call.result_json);
      const content = raw.slice(0, CLI_FILE_VIEW_BYTES);
      return [{ name, origin: JSON.stringify([call.target_id, name]), content, truncated: raw.length > content.length || result?.truncated === true, size: Buffer.byteLength(raw), updatedAt: call.created_at }];
    } catch { return []; }
  });
  return matches.find(match => match.name === target) ?? (new Set(matches.map(match => match.origin)).size === 1 ? matches[0] : undefined);
}

// Older clients could only annotate the first 24,000 characters. Those offsets still
// match the longer source, but new selections must belong to the full revision.
const oldPreviewChars = 24_000;
function annotations(store: CoreStore, bot: string, revision: string, prefixRevision?: string) {
  return store.all("SELECT id,start,end,ciphertext FROM file_annotations WHERE bot_id=? AND revision IN (?,?) ORDER BY rowid", bot, revision, prefixRevision ?? revision)
    .map(row => ({ id: row.id, start: row.start, end: row.end, body: store.decrypt(String(row.ciphertext)) }));
}

function textual(kind: CliFileKind, name: string) {
  return kind === "text" || hasRenderedSource(kind, name);
}

export async function previewAttachment(files: ChatFiles, bot: string, id: string, raw: boolean) {
  const row = files.authorize(id, bot);
  const name = String(row.name), size = Number(row.size);
  const kind = fileKind(name);
  const fileKindForAttachment = kind === "text" && !chatFileFormat(name) ? "binary" : kind;
  const needsBytes = raw || textual(fileKindForAttachment, name);
  if (needsBytes && size > CLI_FILE_MAX_BYTES) throw new IdentityError(413, "文件过大，请下载原件");
  const bytes = needsBytes ? (await files.file(id, bot)).bytes : Buffer.alloc(0);
  return { name, kind: fileKindForAttachment, size, origin: `attachment:${id}`, bytes, updatedAt: undefined };
}

type AttachmentSource = Awaited<ReturnType<typeof previewAttachment>>;

export function filePreview(store: CoreStore, root: string | undefined, target: string | AttachmentSource, bot: string | null, includeHighlighting = true) {
  const name = typeof target === "string" ? target : target.name;
  const header = { kind: "file", path: name, title: path.win32.basename(name) };
  let kind: CliFileKind = typeof target === "string" ? fileKind(target) : target.kind;
  const original = typeof target === "string" ? sharedFile(root, target, textual(kind, name) ? "text" : "metadata") : target;
  const previous = !original && typeof target === "string" ? snapshot(store, target, bot) : undefined;
  const file = original ?? previous;
  if (!file) return { ...header, exists: false as const, content: "未在当前授权共享目录或最近读取记录中找到该文件。可在「设备网络」中配置后端允许读取的目录或让 Agent 调用 device.read 读取。" };
  const { size, updatedAt } = file;
  const streamableLocalMedia = typeof target === "string" && !!original && (kind === "video" || kind === "audio");
  const canDownload = !!original && (size <= CLI_FILE_MAX_BYTES || streamableLocalMedia);
  if (previous && !textual(kind, name)) kind = "text";
  const truncated = previous?.truncated ?? size > CLI_FILE_VIEW_BYTES;
  const content = previous?.content ?? (original && textual(kind, name) ? decodeText(original.bytes.subarray(0, CLI_FILE_VIEW_BYTES), truncated) : "");
  if (content.includes("\0")) kind = "binary";
  const meta = { ...header, exists: true as const, size, updatedAt, canDownload, fileKind: kind };
  if (!textual(kind, name)) return { ...meta, content: "", truncated: false, revision: undefined, prefixRevision: undefined, formatted: undefined, highlights: undefined, annotations: [] };
  let formatted: string | undefined;
  if (bot && !truncated && content.length <= oldPreviewChars && name.toLowerCase().endsWith(".json")) {
    try {
      const pretty = JSON.stringify(JSON.parse(content), null, 2);
      // JSON.parse can round large integers, collapse duplicate keys, or reorder numeric keys.
      const withoutSpacing = (json: string) => json.replace(/"(?:\\.|[^"\\])*"|\s+/g, token => token.startsWith('"') ? token : "");
      if (pretty !== content && pretty.length <= oldPreviewChars && withoutSpacing(content) === withoutSpacing(pretty)) formatted = pretty;
    } catch { /* A partial JSON preview still displays as source. */ }
  }
  const revision = hash(JSON.stringify([file.origin, content, formatted]));
  const prefixRevision = typeof target === "string" && content.length > oldPreviewChars
    ? hash(JSON.stringify([file.origin, content.slice(0, oldPreviewChars), undefined])) : undefined;
  const format = bot && includeHighlighting ? chatFileFormat(name) : undefined;
  const display = formatted ?? content;
  return { ...meta, content, formatted, truncated, revision, prefixRevision,
    ...(format ? { format: format.label, highlights: display.length <= CLI_FILE_HIGHLIGHT_CHARS ? highlightFileSource(format.syntax, display) : undefined } : {}),
    annotations: bot ? annotations(store, bot, revision, prefixRevision) : [] };
}

export function changeFileAnnotation(store: CoreStore, root: string | undefined, data: Record<string, unknown>, remove: boolean, attachment?: AttachmentSource) {
  const bot = text(data.botId, 100), id = text(data.id, 100);
  if (!store.get("SELECT 1 FROM bots WHERE id=? AND status!='deleted'", bot)) throw new IdentityError(404, "助手不存在");
  const file = filePreview(store, root, attachment ?? text(data.path, 1024), bot, false);
  if (!file.exists || !file.revision || file.revision !== text(data.revision, 64)) throw new IdentityError(409, "文件已变化，请重新打开后注释");
  const revision = file.revision;
  if (remove) {
    store.run("DELETE FROM file_annotations WHERE bot_id=? AND revision IN (?,?) AND id=?", bot, revision, file.prefixRevision ?? revision, id);
  } else {
    const { start, end } = data;
    if (typeof start !== "number" || typeof end !== "number" || !Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end < start || end > (file.formatted ?? file.content).length) throw new Error("选区无效");
    const body = text(data.body, 2000);
    const previous = file.annotations.find(note => note.id === id);
    if (previous && (previous.body !== body || previous.start !== start || previous.end !== end)) throw new IdentityError(409, "同一条注释已保存，请重新打开文件");
    if (!previous) store.run("INSERT INTO file_annotations(bot_id,revision,id,start,end,ciphertext) VALUES(?,?,?,?,?,?)", bot, revision, id, start, end, store.encrypt(body));
  }
  return { annotations: annotations(store, bot, revision, file.prefixRevision) };
}
