import { lstat, mkdir, readFile, readdir, readlink, realpath, writeFile } from "node:fs/promises";
import path from "node:path";
import {
  CLI_COMPACT_TEXT, CLI_LIMITS, HISTORY_DAYS, cliRef, isAbsoluteCwd, isCliEffort, isCliModel, isCliNativeId,
  type CliItem,
} from "../../../shared/cli-agents.ts";
import { parseToolEdits } from "../../../shared/cli-tool-edits.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import {
  buildAssistantItem, buildNoticeItem, buildThinkingItem, buildToolItem, buildUserItem, clipUnits, imageLocator, updateToolItem,
  type LocalSession, type ToolItem, type TranscriptImage,
} from "./items.ts";
import type { CliLocalStore } from "./local-store.ts";
import { defaultRunner, type CommandRunner } from "./liveness.ts";
import { OVERLAY_SEQ_OFFSET, OVERLAY_SEQ_STRIDE } from "./session-ledger.ts";
import { list, object, PiError, string, type PiObject } from "./pi-rpc.ts";
import { firstUserPromptTitle } from "./user-title.ts";

export { PiError };

export function piSessionDir(dir: string, cwd: string) {
  const encoded = path.resolve(cwd).replace(/^[/\\]/, "").replace(/[/\\:]/g, "-");
  return path.join(dir, "sessions", `--${encoded}--`);
}

export function piText(content: unknown): string {
  return typeof content === "string" ? content : list(content).map(b => string(b.text)).filter(Boolean).join("\n");
}

const time = (ts: unknown) => Math.max(0, typeof ts === "number" ? Math.floor(ts) : Date.parse(string(ts)) || 0);
const count = (n: unknown) => typeof n === "number" && Number.isSafeInteger(n) && n > 0 ? n : 0;

interface Entry { data: PiObject; offset: number }
export interface PiHistory {
  header: PiObject;
  entries: Entry[];
  row: LocalSession;
  items: CliItem[];
  images: Map<string, TranscriptImage>;
  parent?: string;
}

function branch(entries: Entry[], version: unknown, leaf?: string): Entry[] {
  if (version === 1) return entries;
  const linked = entries.filter(e => string(e.data.id) && "parentId" in e.data);
  if (!linked.length) return entries;
  const nodes = new Map(linked.map(e => [string(e.data.id), e]));
  let id = leaf !== undefined && nodes.has(leaf) ? leaf : string(linked.at(-1)?.data.id);
  const result: Entry[] = [];
  while (id) {
    const entry = nodes.get(id);
    if (!entry) break;
    result.push(entry);
    nodes.delete(id); // corrupted cycles cannot loop
    id = string(entry.data.parentId);
  }
  return result.reverse();
}

export function piToolResult(item: ToolItem, result: PiObject, status: ToolItem["status"]) {
  updateToolItem(item, { status, rawOutput: piText(result.content) });
  // details.diff includes TUI line numbers. Only patch is a unified diff.
  const patch = string(object(result.details).patch);
  if (patch.trim() && (item.name === "edit" || item.name === "write")) {
    item.edits = parseToolEdits([{ path: item.edits?.[0]?.path ?? "", patch }]);
  }
}

export function parsePiHistory(raw: string, file: string, dir: string, mtime: number, leaf?: string,
  windows?: ReadonlyMap<string, number>, withImages = false): PiHistory {
  const records: Entry[] = [];
  let offset = 0;
  for (const line of raw.split("\n")) {
    if (line.trim()) {
      try { records.push({ data: object(JSON.parse(line)), offset }); } catch { /* incomplete append */ }
    }
    offset += Buffer.byteLength(line) + 1;
  }
  const header = records.shift()?.data;
  if (header?.type !== "session" || !isCliNativeId(header.id) || !isAbsoluteCwd(string(header.cwd)) ||
    string(header.cwd).length > CLI_LIMITS.cwd) throw new PiError("invalid", "无效的 Pi 会话");
  const entries = branch(records, header.version, leaf);
  const items: CliItem[] = [], images = new Map<string, TranscriptImage>(), calls = new Map<string, ToolItem>();
  const cwd = string(header.cwd), createdAt = time(header.timestamp);
  const row: LocalSession = {
    engine: "pi", nativeId: header.id, cwd, configDir: dir, transcript: file, state: "stopped",
    title: "", createdAt, lastActivityAt: Math.max(Math.round(mtime), time(entries.at(-1)?.data.timestamp), createdAt),
  };
  let used = 0, cached = 0, inputs = 0, total = 0, title = "";
  for (const [u, { data, offset: pos }] of entries.entries()) {
    const message = object(data.message), ts = time(data.timestamp) || time(message.timestamp) || createdAt;
    const base = (u + 1) * OVERLAY_SEQ_STRIDE;
    let sub = 0;
    const id = () => `pi:${isCliNativeId(data.id) ? data.id.slice(0, 160) : pos}:${sub}`;
    const add = (item: CliItem) => { if (sub < OVERLAY_SEQ_OFFSET) items.push({ ...item, seq: base + sub++ }); };
    const notice = (text: string, error = false) => add(buildNoticeItem({ id: id(), ts, text, level: error ? "error" : "info" }));
    if (data.type === "session_info") title = string(data.name).trim();
    if (data.type === "thinking_level_change") row.effort = isCliEffort("pi", data.thinkingLevel) ? data.thinkingLevel : undefined;
    const model = data.type === "model_change" ? data : message;
    const full = `${string(model.provider)}/${string(model.modelId ?? model.model)}`;
    if (!full.endsWith("/") && isCliModel(full)) row.model = full;
    if (data.type === "compaction") {
      notice(CLI_COMPACT_TEXT + (count(data.tokensBefore) ? ` · ${data.tokensBefore} tokens` : ""));
      used = 0;
    }
    if (data.type === "branch_summary") notice("分支摘要\n" + string(data.summary));
    if (data.type === "custom_message" && data.display !== false) notice(piText(data.content));
    if (data.type !== "message") continue;
    switch (message.role) {
      case "user": {
        const text = piText(message.content);
        const locators: string[] = [];
        for (const block of list(message.content)) {
          if (block.type !== "image" || !string(block.data)) continue;
          const source: TranscriptImage = { kind: "inline", value: string(block.data) };
          const locator = imageLocator(pos, source);
          locators.push(locator);
          if (withImages) images.set(id() + "\n" + locator, source);
        }
        const user = buildUserItem({ id: id(), ts, text, images: locators });
        row.title ||= firstUserPromptTitle(user.text);
        add(user);
        break;
      }
      case "assistant": {
        const usage = object(message.usage);
        const input = count(usage.input) + count(usage.cacheRead) + count(usage.cacheWrite);
        if (input) used = input;
        cached += count(usage.cacheRead);
        inputs += input;
        total += count(usage.totalTokens) || input + count(usage.output);
        const blocks = typeof message.content === "string" ? [{ type: "text", text: message.content }] : list(message.content);
        for (const b of blocks) {
          if (b.type === "thinking") add(buildThinkingItem({ id: id(), ts, text: string(b.thinking) }));
          if (b.type === "text") add(buildAssistantItem({ id: id(), ts, text: string(b.text) }));
          if (b.type === "toolCall" && sub < OVERLAY_SEQ_OFFSET) {
            add(buildToolItem({ id: id(), ts, name: string(b.name), input: b.arguments, status: "running" }));
            calls.set(string(b.id), items.at(-1) as ToolItem);
          }
        }
        if (message.stopReason === "error") notice(string(message.errorMessage) || "Pi 请求失败", true);
        if (message.stopReason === "aborted") add({ kind: "turn", id: id(), ts, phase: "aborted" });
        break;
      }
      case "toolResult": {
        const call = calls.get(string(message.toolCallId));
        if (call) piToolResult(call, message, message.isError ? "error" : "ok");
        break;
      }
      case "bashExecution":
        add(buildToolItem({ id: id(), ts, name: "bash", input: message.command, output: message.output,
          status: message.cancelled || message.exitCode ? "error" : "ok" }));
    }
  }
  const resolvedTitle = clipUnits(title || row.title || "", CLI_LIMITS.title);
  row.title = resolvedTitle;
  if (title) row.titleSource = "native";
  else if (resolvedTitle) row.titleSource = "prompt";
  const window = windows?.get(row.model ?? "");
  if (used) row.context = { used, ...(window ? { window } : {}), totalTokens: total, cacheHitRate: cached / inputs };
  return { header, entries, row, items, images, parent: string(header.parentSession) || undefined };
}

// Resolve file names from discovery only. Never follow parentSession or a symlink supplied by a transcript.
export async function checkPiPath(dir: string, file: string, workerSpace = false) {
  const root = path.join(dir, "sessions"), parent = path.dirname(file);
  if (path.dirname(parent) !== root || !file.endsWith(".jsonl") || !(await lstat(parent)).isDirectory()) {
    throw new PiError("invalid", "无效的 Pi 会话路径");
  }
  const info = await lstat(file);
  if (!info.isFile() || (workerSpace && info.nlink !== 1) ||
    path.dirname(path.dirname(await realpath(file))) !== await realpath(root)) {
    throw new PiError("invalid", "无效的 Pi 会话路径");
  }
  return info;
}

export async function readPiHistory(dir: string, file: string, leaf?: string, windows?: ReadonlyMap<string, number>,
  images = false, workerSpace = false) {
  const info = await checkPiPath(dir, file, workerSpace);
  return parsePiHistory(await readFile(file, "utf8"), file, dir, info.mtimeMs, leaf, windows, images);
}

export async function createPiSessionFile(dir: string, cwd: string, id: string) {
  const folder = piSessionDir(dir, cwd);
  await mkdir(folder, { recursive: true, mode: 0o700 });
  if (!(await lstat(folder)).isDirectory()) throw new PiError("invalid", "无效的 Pi 会话路径");
  const timestamp = new Date().toISOString();
  const file = path.join(folder, `${timestamp.replace(/[:.]/g, "-")}_${id}.jsonl`);
  const header = { type: "session", version: 3, id, timestamp, cwd };
  await writeFile(file, JSON.stringify(header) + "\n", { mode: 0o600, flag: "wx" });
  return file;
}

export async function forkPiHistory(source: PiHistory, cwd: string, id: string, itemId?: string, dir = source.row.configDir) {
  const { row, header, entries } = source;
  const seq = itemId ? source.items.find(i => i.id === itemId)?.seq : undefined;
  if (itemId && !seq) throw new PiError("invalid", "分叉位置已变化");
  if (!entries.length) throw new PiError("invalid", "此会话没有本地记录，无法分叉");
  const selected = seq ? entries.slice(0, Math.floor(seq / OVERLAY_SEQ_STRIDE)) : entries;
  const folder = piSessionDir(dir, cwd);
  await mkdir(folder, { recursive: true, mode: 0o700 });
  if (!(await lstat(folder)).isDirectory()) throw new PiError("invalid", "无效的 Pi 会话路径");
  const timestamp = new Date().toISOString();
  const file = path.join(folder, `${timestamp.replace(/[:.]/g, "-")}_${id}.jsonl`);
  const fork = { ...header, timestamp, id, cwd, parentSession: row.transcript };
  await writeFile(file, [fork, ...selected.map(e => e.data)].map(e => JSON.stringify(e)).join("\n") + "\n", { mode: 0o600, flag: "wx" });
  return file;
}

export async function scanPiHistory(dir: string, store: CliLocalStore, windows: ReadonlyMap<string, number>,
  leaves: ReadonlyMap<string, string>, workerDir?: string) {
  const result = new Map<string, LocalSession>(), byFile = new Map<string, string>(), parents = new Map<string, string>();
  const cutoff = Date.now() - HISTORY_DAYS * 86_400_000;
  const folders = async (base: string) => {
    const root = path.join(base, "sessions");
    const subs = await readdir(root, { withFileTypes: true }).catch(() => []);
    return subs.filter(sub => sub.isDirectory()).map(sub => ({ base, folder: path.join(root, sub.name) }));
  };
  // Resolve parentSession references only among discovered files, including
  // an ordinary fork of a worker (or a new team worker forked from a lead).
  const paths = await folders(dir);
  if (workerDir) paths.push(...await folders(workerDir));
  for (const { base, folder } of paths) {
    for (const name of await readdir(folder, { withFileTypes: true }).catch(() => [])) {
      if (!name.isFile() || !name.name.endsWith(".jsonl")) continue;
      const file = path.join(folder, name.name);
      try {
        const { size, mtimeMs: modified, nlink } = await lstat(file);
        if (base === workerDir && nlink !== 1) continue;
        // scan_files.mtime_ms is an INTEGER, while file systems can provide fractional ms.
        const mtimeMs = Math.round(modified);
        if (mtimeMs < cutoff || !size || store.isClosed) continue;
        const hit = store.scanFile(file), leaf = leaves.get(file);
        let cached = hit?.engine === "pi" && hit.size === size && hit.mtimeMs === mtimeMs
          ? hit.head as { row: LocalSession; parent?: string; leaf?: string } : undefined;
        if (!cached || cached.leaf !== leaf) {
          const { row, parent } = await readPiHistory(base, file, leaf, windows, false, base === workerDir);
          cached = { row, parent, leaf };
          // Cache failure must not hide a readable transcript from discovery.
          if (!store.isClosed) {
            try { store.putScanFile({ engine: "pi", path: file, size, mtimeMs, nativeId: row.nativeId, head: cached, updatedAt: Date.now() }); }
            catch { /* Read it again next scan. */ }
          }
        }
        const row = { ...cached.row, configDir: dir }, id = row.nativeId;
        if (base === workerDir) {
          if (result.has(id)) continue;
          row.workerSpace = true;
        }
        if (row.context && row.model && windows.has(row.model)) row.context = { ...row.context, window: windows.get(row.model) };
        if (store.isArchived(cliRef("pi", id))) row.archived = true;
        if (cached.parent) parents.set(id, cached.parent);
        byFile.set(file, id);
        result.set(id, row);
      } catch { /* skip unreadable or incomplete files independently */ }
    }
  }
  for (const [id, file] of parents) {
    const parent = byFile.get(file);
    if (parent) result.get(id)!.forkOf = parent;
  }
  return result;
}

function piPathKey(file: string, platform: NodeJS.Platform) {
  const key = normalizeFsKey(file, platform);
  return platform === "darwin" ? key.replace(/^\/private(?=\/(?:var|tmp|etc)(?:\/|$))/, "") : key;
}

export async function samePiSessionFile(left: string, right: string, platform: NodeJS.Platform) {
  const api = platform === "win32" ? path.win32 : path.posix;
  const canonical = async (file: string) => piPathKey(await realpath(file).catch(() => api.resolve(file)), platform);
  const [a, b] = await Promise.all([canonical(left), canonical(right)]);
  return a === b;
}

interface Writer { pid?: number; cwd?: string; session?: string }

// Pi sets process.title, which can replace the original argv on Unix. For an
// anonymous process correlate its cwd with recent writes, never just its name.
export async function piWriters(platform: NodeJS.Platform, owned: ReadonlySet<number>, run: CommandRunner = defaultRunner) {
  const win = platform === "win32";
  const snapshot = win
    ? await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command",
      "Get-CimInstance Win32_Process -Filter \"Name='node.exe' OR Name='pi.exe' OR Name='pi-rpc.exe'\" | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }"], { timeoutMs: 4000 })
    : await run("ps", ["-axo", "pid=,command="], { timeoutMs: 3000 });
  if (snapshot.code) throw new PiError("open_elsewhere", "无法确认 Pi 会话是否已在电脑上打开");
  const writers: Writer[] = [];
  for (const line of snapshot.stdout.split(/\r?\n/)) {
    const match = /^\s*(\d+)\s+(.+)$/.exec(line);
    if (!match || owned.has(Number(match[1]))) continue;
    const [, pid, cmd] = match;
    if (!/^(?:"[^"]*[/\\]|[^\s"]*[/\\])?pi(?:-rpc)?(?:\.exe|\.cmd)?"?(?:\s|$)/i.test(cmd) &&
        !/^(?:"[^"]+"|\S*node(?:\.exe)?)\s+"?[^\r\n]*[/\\](?:pi(?:-rpc)?(?:\.js)?|pi-coding-agent[/\\]dist[/\\]cli\.js)"?(?:\s|$)/i.test(cmd)) continue;
    if (/(?:^|\s)--no-session(?:\s|$)/.test(cmd)) continue;
    const flag = /(?:^|\s)--session(?:-id)?(?:=|\s+)(?:"([^"]+)"|(\S+))/.exec(cmd);
    let cwd: string | undefined;
    if (platform === "linux") cwd = await readlink(`/proc/${pid}/cwd`).catch(() => undefined);
    if (platform === "darwin") {
      const out = await run("/usr/sbin/lsof", ["-a", "-p", pid, "-d", "cwd", "-Fn"], { timeoutMs: 1000 });
      cwd = out.stdout.split("\n").find(s => s.startsWith("n/"))?.slice(1);
    }
    writers.push({ pid: Number(pid), cwd, session: flag?.[1] || flag?.[2] });
  }
  return writers;
}

function matchesExplicitPiWriter(row: LocalSession, w: Writer, platform: NodeJS.Platform): boolean {
  if (!w.session) return false;
  const api = platform === "win32" ? path.win32 : path.posix;
  if (row.nativeId === w.session || (w.session.length >= 4 && row.nativeId.startsWith(w.session))) return true;
  if (api.isAbsolute(w.session)) {
    return piPathKey(row.transcript, platform) === piPathKey(w.session, platform);
  }
  return piPathKey(api.basename(row.transcript), platform) === piPathKey(api.basename(w.session), platform);
}

export function piWriter(row: LocalSession, writers: Writer[], platform: NodeJS.Platform = process.platform) {
  for (const w of writers) {
    if (w.session) {
      if (matchesExplicitPiWriter(row, w, platform)) return "explicit";
    } else if ((!w.cwd || piPathKey(w.cwd, platform) === piPathKey(row.cwd, platform)) &&
        Date.now() - row.lastActivityAt < 15_000) return "unknown";
  }
  return null;
}

export function piWriterPids(row: LocalSession, writers: Writer[], platform: NodeJS.Platform = process.platform): number[] {
  const pids: number[] = [];
  for (const w of writers) {
    if (w.pid && Number.isInteger(w.pid) && w.pid > 1 && matchesExplicitPiWriter(row, w, platform) && !pids.includes(w.pid)) {
      pids.push(w.pid);
    }
  }
  return pids;
}
