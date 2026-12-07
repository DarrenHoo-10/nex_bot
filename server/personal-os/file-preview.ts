import { closeSync, existsSync, fstatSync, openSync, readSync, realpathSync, statSync } from "node:fs";
import path from "node:path";
import { chatFileFormat } from "../../shared/chat-file-formats.ts";
import { highlightFileSource } from "./file-syntax.ts";
import { IdentityError } from "./identity-provider.ts";
import { type CoreStore, hash, text } from "./store.ts";

const previewLimit = 24_000;

export function decodeText(bytes: Buffer, partial: boolean): string {
  // Windows tools commonly write PowerShell scripts, CSV and .reg files in UTF-16.
  const bom = bytes.length >= 2 ? bytes.readUInt16BE(0) : 0;
  const encoding = bom === 0xfffe ? "utf-16le" : bom === 0xfeff ? "utf-16be" : "utf-8";
  // Preserve UTF-8 BOMs and the existing replacement behavior for malformed bytes.
  return new TextDecoder(encoding, { ignoreBOM: encoding === "utf-8" }).decode(bytes, { stream: partial });
}

function source(store: CoreStore, root: string | undefined, target: string, bot: string | null) {
  if (root && existsSync(root)) {
    const base = realpathSync(root);
    const candidate = path.resolve(base, target);
    if ((candidate === base || candidate.startsWith(base.endsWith(path.sep) ? base : base + path.sep)) && existsSync(candidate)) {
      const file = realpathSync(candidate);
      const relative = path.relative(base, file);
      if (relative && !relative.startsWith(".." + path.sep) && relative !== ".." && !path.isAbsolute(relative)) {
        if (statSync(file).isFile()) {
          const fd = openSync(file, "r");
          try {
            const stat = fstatSync(fd);
            const buffer = Buffer.alloc(Math.min(stat.size, previewLimit * 4));
            const length = readSync(fd, buffer, 0, buffer.length, 0);
            const decoded = decodeText(buffer.subarray(0, length), stat.size > length);
            return { origin: file, content: decoded.slice(0, previewLimit), truncated: decoded.length > previewLimit || stat.size > length, size: stat.size, updatedAt: stat.mtimeMs };
          } finally { closeSync(fd); }
        }
      }
    }
  }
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
      const content = raw.slice(0, previewLimit);
      return [{ name, origin: JSON.stringify([call.target_id, name]), content, truncated: raw.length > previewLimit || result?.truncated === true, size: Buffer.byteLength(raw), updatedAt: call.created_at }];
    } catch { return []; }
  });
  return matches.find(match => match.name === target) ?? (new Set(matches.map(match => match.origin)).size === 1 ? matches[0] : undefined);
}

function annotations(store: CoreStore, bot: string, revision: string) {
  return store.all("SELECT id,start,end,ciphertext FROM file_annotations WHERE bot_id=? AND revision=? ORDER BY rowid", bot, revision)
    .map(row => ({ id: row.id, start: row.start, end: row.end, body: store.decrypt(String(row.ciphertext)) }));
}

export function filePreview(store: CoreStore, root: string | undefined, target: string, bot: string | null, includeHighlighting = true) {
  const header = { kind: "file", path: target, title: path.win32.basename(target) };
  const file = source(store, root, target, bot);
  if (!file) return { ...header, exists: false as const, content: "未在当前授权共享目录或最近读取记录中找到该文件。可在「设备网络」中配置后端允许读取的目录或让 Agent 调用 device.read 读取。" };
  const { content, size, updatedAt, truncated } = file;
  if (content.includes("\0")) throw new IdentityError(415, "该文件包含二进制内容，无法按文本预览");
  let formatted: string | undefined;
  if (bot && !truncated && target.toLowerCase().endsWith(".json")) {
    try {
      const pretty = JSON.stringify(JSON.parse(content), null, 2);
      // JSON.parse can round large integers, collapse duplicate keys, or reorder numeric keys.
      const withoutSpacing = (json: string) => json.replace(/"(?:\\.|[^"\\])*"|\s+/g, token => token.startsWith('"') ? token : "");
      if (pretty !== content && pretty.length <= previewLimit && withoutSpacing(content) === withoutSpacing(pretty)) formatted = pretty;
    } catch { /* A partial JSON preview still displays as source. */ }
  }
  const revision = hash(JSON.stringify([file.origin, content, formatted]));
  const format = bot && includeHighlighting ? chatFileFormat(target) : undefined;
  return { ...header, exists: true as const, content, formatted, truncated, size, updatedAt, revision,
    ...(format ? { format: format.label, highlights: highlightFileSource(format.syntax, formatted ?? content) } : {}),
    annotations: bot ? annotations(store, bot, revision) : [] };
}

export function changeFileAnnotation(store: CoreStore, root: string | undefined, data: Record<string, unknown>, remove: boolean) {
  const bot = text(data.botId, 100), target = text(data.path, 1024), id = text(data.id, 100);
  if (!store.get("SELECT 1 FROM bots WHERE id=? AND status!='deleted'", bot)) throw new IdentityError(404, "助手不存在");
  const file = filePreview(store, root, target, bot, false);
  if (!file.exists || file.revision !== text(data.revision, 64)) throw new IdentityError(409, "文件已变化，请重新打开后注释");
  if (remove) {
    store.run("DELETE FROM file_annotations WHERE bot_id=? AND revision=? AND id=?", bot, file.revision, id);
  } else {
    const { start, end } = data;
    if (typeof start !== "number" || typeof end !== "number" || !Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end < start || end > (file.formatted ?? file.content).length) throw new Error("选区无效");
    const body = text(data.body, 2000);
    const previous = file.annotations.find(note => note.id === id);
    if (previous && (previous.body !== body || previous.start !== start || previous.end !== end)) throw new IdentityError(409, "同一条注释已保存，请重新打开文件");
    if (!previous) store.run("INSERT INTO file_annotations(bot_id,revision,id,start,end,ciphertext) VALUES(?,?,?,?,?,?)", bot, file.revision, id, start, end, store.encrypt(body));
  }
  return { annotations: annotations(store, bot, file.revision) };
}
