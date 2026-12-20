// NexAgent "open with default app" / "show in folder" for files on this computer.
// The page asking comes from Core, so the main process checks the target itself:
// an absolute, existing local file (no network shares), and never an executable
// or script, which the shell would run instead of open.
import { createReadStream } from "node:fs";
import { stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { Readable } from "node:stream";

const MEDIA_MIME = {
  mp4: "video/mp4",
  m4v: "video/mp4",
  webm: "video/webm",
  mov: "video/quicktime",
  mp3: "audio/mpeg",
  wav: "audio/wav",
  ogg: "audio/ogg",
  m4a: "audio/mp4",
};

const RUNNABLE = {
  win32: "exe com bat cmd ps1 psm1 psd1 vbs vbe js jse wsf wsh msi msp mst scr hta cpl lnk url reg jar pif scf inf msc appref-ms application gadget diagcab settingcontent-ms library-ms search-ms",
  darwin: "app command tool sh bash zsh csh pkg mpkg terminal workflow scpt scptd applescript action jar",
  linux: "desktop sh bash zsh run appimage bin jar",
};

/** The checked absolute path, or why it may not be opened. */
export async function localFileTarget(value, { reveal = false, platform = process.platform, homedir = os.homedir() } = {}) {
  // eslint-disable-next-line no-control-regex
  if (typeof value !== "string" || !value || value.length > 4096 || /[\u0000-\u001f]/.test(value)) return { error: "无效的路径" };
  const expanded = /^~(?:[\\/]|$)/.test(value) ? path.join(homedir, value.slice(1)) : value;
  if (/^[\\/]{2}/.test(expanded) || !path.isAbsolute(expanded)) return { error: "无效的路径" };
  const target = path.resolve(expanded);
  if (/^[\\/]{2}/.test(target) || (platform === "win32" && target.slice(2).includes(":"))) return { error: "无效的路径" };
  let info;
  try { info = await stat(target); } catch { return { error: "文件不存在" }; }
  if (!info.isFile() && !(reveal && info.isDirectory())) return { error: "不是普通文件" };
  if (!reveal) {
    const extension = path.extname(target).slice(1).toLowerCase();
    const runnable = new Set((RUNNABLE[platform] ?? RUNNABLE.linux).split(" "));
    if (runnable.has(extension)) return { error: "这类文件可能会被直接运行，请在文件夹中打开" };
  }
  return { path: target };
}

/** Validates an existing local video/audio file for direct Range streaming inside the client. */
export async function localMediaTarget(value, options) {
  const checked = await localFileTarget(value, options);
  if (checked.error) return checked;
  const ext = path.extname(checked.path).slice(1).toLowerCase();
  const mime = MEDIA_MIME[ext];
  if (!mime) return { error: "不支持直接预览这种媒体格式" };
  let info;
  try { info = await stat(checked.path); } catch { return { error: "文件不存在" }; }
  if (!info.isFile()) return { error: "不是普通文件" };
  return { path: checked.path, mime, size: info.size };
}

/** Streams a local video/audio file with HTTP Range (206) support so large files play without buffering. */
export async function localMediaResponse(request, entry) {
  let total = entry.size;
  try {
    const info = await stat(entry.path);
    if (!info.isFile()) return new Response("Not found", { status: 404 });
    total = info.size;
  } catch {
    return new Response("Not found", { status: 404 });
  }
  const baseHeaders = {
    "Content-Type": entry.mime,
    "Accept-Ranges": "bytes",
    "Cache-Control": "no-store",
    "X-Content-Type-Options": "nosniff",
  };
  const rawRange = request.headers.get("range");
  let start = 0;
  let end = Math.max(0, total - 1);
  let status = 200;
  if (rawRange && total > 0) {
    const match = /^bytes=(\d*)-(\d*)$/i.exec(rawRange.trim());
    if (!match || (!match[1] && !match[2])) {
      return new Response(null, { status: 416, headers: { "Content-Range": `bytes */${total}`, "Accept-Ranges": "bytes", "Cache-Control": "no-store" } });
    }
    if (!match[1]) {
      const suffix = Number(match[2]);
      if (!Number.isSafeInteger(suffix) || suffix <= 0) {
        return new Response(null, { status: 416, headers: { "Content-Range": `bytes */${total}`, "Accept-Ranges": "bytes", "Cache-Control": "no-store" } });
      }
      start = Math.max(0, total - suffix);
      end = total - 1;
    } else {
      start = Number(match[1]);
      end = match[2] ? Math.min(total - 1, Number(match[2])) : total - 1;
    }
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start >= total || start > end) {
      return new Response(null, { status: 416, headers: { "Content-Range": `bytes */${total}`, "Accept-Ranges": "bytes", "Cache-Control": "no-store" } });
    }
    status = 206;
  }
  const length = total === 0 ? 0 : end - start + 1;
  const headers = {
    ...baseHeaders,
    "Content-Length": String(length),
    ...(status === 206 ? { "Content-Range": `bytes ${start}-${end}/${total}` } : {}),
  };
  if (request.method === "HEAD" || length === 0) return new Response(null, { status, headers });
  const stream = createReadStream(entry.path, { start, end });
  return new Response(Readable.toWeb(stream), { status, headers });
}
