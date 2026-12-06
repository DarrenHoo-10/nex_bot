// NexAgent "open with default app" / "show in folder" for files on this computer.
// The page asking comes from Core, so the main process checks the target itself:
// an absolute, existing local file (no network shares), and never an executable
// or script, which the shell would run instead of open.
import { stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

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
