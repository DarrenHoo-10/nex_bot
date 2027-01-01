// The official CLI and its ACP server share the same on-device conversations.
// Discover metadata here, and open transcript content only for a read/watch/search.
import { existsSync } from "node:fs";
import { lstat, mkdir, open, readFile, readdir, realpath, rename, rm, writeFile } from "node:fs/promises";
import { execFile } from "node:child_process";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { isUint8Array } from "node:util/types";
import { fileURLToPath } from "node:url";
import { CLI_LIMITS, MAX_SESSIONS, isCliModel, type CliItem } from "../../../shared/cli-agents.ts";
import { buildAssistantItem, buildNoticeItem, buildThinkingItem, buildToolItem, buildUserItem, clipUnits, type LocalSession } from "./items.ts";
import { getEnvVar } from "./account-env.ts";
import { agyWorkerSummaries } from "./agy-worker.ts";
import { defaultRunner, type CommandRunner } from "./liveness.ts";
import { systemProxyEnvironment } from "./system-proxy.ts";
import { firstUserPromptTitle } from "./user-title.ts";

const RECENT = MAX_SESSIONS;
const TOOL_NAME_LIMIT = 120;
const SAFE_NATIVE_ID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const NON_WRITERS = new Set(["models", "agents", "agent", "install", "update", "changelog", "help", "mcp", "mic-serve", "plugin", "plugins", "--help", "-h", "--version"]);

export type AgyRecord = Record<string, unknown>;
export const agyRecord = (value: unknown): AgyRecord =>
  value && typeof value === "object" && !Array.isArray(value) ? value as AgyRecord : {};
export const agyString = (value: unknown): string => typeof value === "string" ? value : "";
export const agyArray = (value: unknown): unknown[] => Array.isArray(value) ? value : [];
export const isAgyId = (value: unknown): value is string => typeof value === "string" && SAFE_NATIVE_ID.test(value);

export function agyConfigDir(
  env: NodeJS.ProcessEnv = process.env,
  home = os.homedir(),
  platform: NodeJS.Platform = process.platform,
): string {
  const api = platform === "win32" ? path.win32 : path.posix;
  const configured = getEnvVar(env, "ANTIGRAVITY_CLI_CONFIG_DIR", platform)?.trim();
  return configured && api.isAbsolute(configured) ? api.resolve(configured) : api.join(home, ".gemini", "antigravity-cli");
}

export function supportsAgyAcp(version: string | null): boolean {
  const [major, minor, patch] = version?.match(/\b(\d+)\.(\d+)\.(\d+)\b/)?.slice(1).map(Number) ?? [];
  return major > 1 || (major === 1 && (minor > 5 || (minor === 5 && patch >= 15)));
}

/** AGY uses Go's proxy environment, while a Windows GUI may only have WinINET set. */
/** AGY follows the same system-proxy rule as every NexAgent launch (see `system-proxy.ts`). */
export async function agyProxyEnvironment(
  platform: NodeJS.Platform, env: NodeJS.ProcessEnv, run: CommandRunner = defaultRunner,
): Promise<Record<string, string>> {
  return systemProxyEnvironment(platform, env, run);
}

export async function agyJson(file: string, onError?: (error: unknown) => void): Promise<AgyRecord> {
  try {
    const info = await lstat(file);
    if (!info.isFile()) return {};
    if (info.size > 4 * 1024 * 1024) {
      onError?.(new Error(`AGY cache exceeds 4 MiB limit: ${file}`));
      return {};
    }
    return agyRecord(JSON.parse((await readFile(file, "utf8")).replace(/^\uFEFF/, "")));
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") onError?.(error);
    return {};
  }
}

export async function agyTranscript(dir: string, id: string, resolvedRoot?: string, onError?: (error: unknown) => void): Promise<string> {
  if (!isAgyId(id)) return "";
  try {
    const root = resolvedRoot ?? await realpath(dir);
    if (!root) return "";
    for (const name of ["transcript_full.jsonl", "transcript.jsonl"]) {
      const requested = path.join(root, "brain", id, ".system_generated", "logs", name);
      const resolved = await realpath(requested).catch((error) => {
        if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") onError?.(error);
        return "";
      });
      if (resolved !== requested) continue;
      const info = await lstat(resolved).catch((error) => {
        if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") onError?.(error);
        return null;
      });
      if (info?.isFile()) return resolved;
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") onError?.(error);
    // A new ACP session can exist before its first transcript is exported.
  }
  return "";
}

// Read one length-delimited protobuf field from AGY's local summary. Skip unrelated
// fields without decoding their contents. Unknown wire types or bad lengths fail open.
function summaryField(bytes: Uint8Array | undefined, field: number): Uint8Array | undefined {
  if (!bytes) return;
  let pos = 0;
  const varint = () => {
    let value = 0;
    for (let shift = 0; shift <= 28 && pos < bytes.length; shift += 7) {
      const byte = bytes[pos++];
      value += (byte & 127) * 2 ** shift;
      if (byte < 128) return value;
    }
    return -1;
  };
  while (pos < bytes.length) {
    const tag = varint();
    if (tag < 8 || tag > 0xffffffff) return;
    switch (tag & 7) {
      case 0: {
        // A skipped int64 can take up to ten bytes.
        const start = pos;
        while (pos < bytes.length && bytes[pos++] >= 128) {
          if (pos - start >= 10) return;
        }
        break;
      }
      case 1: pos += 8; break;
      case 2: {
        const size = varint();
        if (size < 0 || size > bytes.length - pos) return;
        if ((tag >>> 3) === field) return bytes.subarray(pos, pos + size);
        pos += size;
        break;
      }
      case 5: pos += 4; break;
      default: return;
    }
  }
}

function isWorkflowChild(id: string, raw: Uint8Array): boolean {
  // run_workflow can leave parent_conversation_id empty and nesting_depth zero.
  // raw_summary still identifies the caller (17.12.1.1) and tool (17.12.1.3.2).
  const origin = summaryField(summaryField(raw, 17), 12);
  const invocation = summaryField(origin, 1);
  const parent = summaryField(invocation, 1);
  const tool = summaryField(summaryField(invocation, 3), 2);
  if (parent?.length !== 36 || !tool || Buffer.from(tool).toString() !== "run_workflow") return false;
  const caller = Buffer.from(parent).toString();
  return isAgyId(caller) && caller.toLowerCase() !== id.toLowerCase();
}

function nativeSummaries(dir: string, onError?: (error: unknown) => void): { rows: AgyRecord[]; hiddenIds: Set<string> } {
  const dbPath = path.join(dir, "conversation_summaries.db");
  if (!existsSync(dbPath)) return { rows: [], hiddenIds: new Set() };
  let db: DatabaseSync | undefined;
  try {
    db = new DatabaseSync(dbPath, { readOnly: true });
    db.exec("PRAGMA query_only = 1; PRAGMA busy_timeout = 50");
    const hasSummariesTable = Boolean(
      db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'conversation_summaries'").get(),
    );
    if (!hasSummariesTable) return { rows: [], hiddenIds: new Set() };
    const columns = new Set(
      (db.prepare("PRAGMA table_info(conversation_summaries)").all() as Array<{ name?: unknown }>)
        .map((column) => agyString(column.name)),
    );
    const hasParentCol = columns.has("parent_conversation_id");
    const hasDepthCol = columns.has("nesting_depth");
    const hasParentsTable = Boolean(
      db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'conversation_parents'").get(),
    );
    const childConditions: string[] = [];
    if (hasParentCol) childConditions.push("COALESCE(parent_conversation_id, '') != ''");
    if (hasDepthCol) childConditions.push("COALESCE(nesting_depth, 0) > 0");
    // Keep the exclusions and the recent list on one snapshot while AGY spawns workers.
    db.exec("BEGIN");
    const hiddenIds = new Set<string>();
    if (childConditions.length) {
      const hidden = db.prepare(`SELECT conversation_id FROM conversation_summaries WHERE ${childConditions.join(" OR ")}`).all() as Array<{ conversation_id?: unknown }>;
      for (const row of hidden) if (isAgyId(row.conversation_id)) hiddenIds.add(row.conversation_id);
    }
    if (hasParentsTable) {
      const linked = db.prepare("SELECT conversation_id FROM conversation_parents").all() as Array<{ conversation_id?: unknown }>;
      for (const row of linked) if (isAgyId(row.conversation_id)) hiddenIds.add(row.conversation_id);
    }
    if (columns.has("raw_summary")) {
      // Only decode bounded candidates. A tool name in the preview is insufficient.
      const candidates = db.prepare(`SELECT conversation_id, raw_summary FROM conversation_summaries
        WHERE typeof(raw_summary) = 'blob' AND length(raw_summary) <= 65536
        AND instr(raw_summary, CAST('run_workflow' AS BLOB)) > 0`);
      for (const { conversation_id: id, raw_summary: raw } of candidates.iterate()) {
        if (isAgyId(id) && !hiddenIds.has(id) && isUint8Array(raw) && isWorkflowChild(id, raw)) hiddenIds.add(id);
      }
    }
    // Reuse the same exclusion before LIMIT and when merging the JSON cache.
    const createdCol = columns.has("created_time") ? ", created_time" : columns.has("created_at") ? ", created_at" : "";
    const rows = db.prepare(`SELECT conversation_id, status, not_fully_idle, killed, title, workspace_uris, last_modified_time${createdCol}
      FROM conversation_summaries WHERE conversation_id NOT IN (SELECT value FROM json_each(?))
      ORDER BY last_modified_time DESC LIMIT ?`).all(JSON.stringify([...hiddenIds]), RECENT);
    db.exec("COMMIT");
    return { rows, hiddenIds };
  } catch (error) {
    onError?.(error);
    return { rows: [], hiddenIds: new Set() };
  } finally {
    db?.close();
  }
}

function workspacePath(value: unknown, platform: NodeJS.Platform): string {
  if (typeof value !== "string") return "";
  try {
    const cwd = value.startsWith("file:") ? fileURLToPath(value, { windows: platform === "win32" }) : value;
    const fsPath = platform === "win32" ? path.win32 : path.posix;
    if (cwd.length <= CLI_LIMITS.cwd && fsPath.isAbsolute(cwd)) return cwd;
  } catch {
    // Non-local workspaces are outside this executor.
  }
  return "";
}

function workspaces(value: unknown): unknown[] {
  if (typeof value !== "string") return agyArray(value);
  try { return agyArray(JSON.parse(value)); } catch { return []; }
}

export interface AgyNativeSession {
  row: LocalSession;
  working: boolean;
}

function parseAgyTimestamp(value: unknown): number {
  const raw = agyString(value).trim();
  if (!raw || /^0001-01-01(?:$|[\sT])/.test(raw)) return 0;
  // Go SQLite rows format timestamps with a space instead of ISO "T", which V8 misparses for low years.
  const parsed = Date.parse(raw.replace(/^(\d{4}-\d{2}-\d{2})\s+/, "$1T"));
  return Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
}

export async function scanAgyHistory(dir: string, platform: NodeJS.Platform, desktop = false, onError?: (error: unknown) => void,
  workerSpace = false): Promise<AgyNativeSession[]> {
  const [cached, last] = await Promise.all([
    agyJson(path.join(dir, "cache", "conversation_metadata.json"), onError),
    agyJson(path.join(dir, "cache", "last_conversations.json"), onError),
  ]);
  const metadata = agyRecord(cached.conversations);
  const cwdById = new Map(Object.entries(last).filter((pair): pair is [string, string] => isAgyId(pair[1])).map(([cwd, id]) => [id, cwd]));
  const { rows: summaryRows, hiddenIds } = nativeSummaries(dir, onError);
  const summaries = new Map(summaryRows.filter((row) => isAgyId(row.conversation_id)).map((row) => [row.conversation_id as string, row]));
  if (workerSpace) {
    try {
      for (const row of agyWorkerSummaries(dir)) {
        if (isAgyId(row.conversation_id) && !summaries.has(row.conversation_id)) summaries.set(row.conversation_id, row);
      }
    } catch (error) { onError?.(error); }
  }
  const isInternalOrSubagent = (id: string) => {
    if (hiddenIds.has(id)) return true;
    const cachedRow = agyRecord(metadata[id]);
    const fallback = agyRecord(cachedRow.summary);
    return Boolean(cachedRow.is_internal || fallback.Internal || agyString(fallback.ParentConversationID));
  };
  const timestamp = (id: string) => {
    const summary = summaries.get(id);
    const cachedSummary = agyRecord(agyRecord(metadata[id]).summary);
    return parseAgyTimestamp(summary?.last_modified_time ?? cachedSummary.UpdatedAt);
  };
  const ids = [...new Set([...summaries.keys(), ...Object.keys(metadata).filter(isAgyId)])]
    .filter((id) => !isInternalOrSubagent(id))
    .sort((a, b) => timestamp(b) - timestamp(a))
    .slice(0, RECENT);
  const root = await realpath(dir).catch((error) => {
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") onError?.(error);
    return "";
  });
  const rows = await Promise.all(ids.map(async (id): Promise<AgyNativeSession | null> => {
    const cachedRow = agyRecord(metadata[id]);
    const summary = summaries.get(id);
    const fallback = agyRecord(cachedRow.summary);
    const cwd = [...workspaces(summary?.workspace_uris), ...agyArray(fallback.WorkspaceURIs), cwdById.get(id)]
      .map((value) => workspacePath(value, platform)).find(Boolean);
    // The App also has conversations without a local workspace. Keep their history
    // browsable without assigning a made-up project or launch directory.
    if (!cwd && !desktop) return null;
    const transcript = await agyTranscript(dir, id, root, onError);
    if (!transcript && !summary) return null;
    const transcriptInfo = transcript ? await lstat(transcript).catch(() => null) : null;
    const lastActivityAt = timestamp(id) || Math.trunc(transcriptInfo?.mtimeMs ?? 0);
    const createdAt = parseAgyTimestamp(summary?.created_time ?? summary?.created_at ?? fallback.CreatedAt)
      || (transcriptInfo && transcriptInfo.birthtimeMs > 0 ? Math.trunc(transcriptInfo.birthtimeMs) : 0);
    const working = !summary?.killed && (summary?.status === "CASCADE_RUN_STATUS_RUNNING" || Boolean(summary?.not_fully_idle));
    if (!transcript && !working && !lastActivityAt) return null;
    const archived = await isAgyArchived(dir, id);
    const nativeTitle = agyString(summary?.title ?? fallback.Title).trim();
    const derivedTitle = nativeTitle || (transcript ? await agyFirstUserTitle(transcript, transcriptInfo) : "");
    const titleSource = nativeTitle ? ("native" as const) : derivedTitle ? ("prompt" as const) : undefined;
    return {
      working,
      row: {
        engine: "agy", nativeId: id, cwd: cwd ?? "", configDir: dir, transcript, state: "stopped",
        ...(workerSpace ? { workerSpace: true } : {}),
        title: clipUnits(derivedTitle, CLI_LIMITS.title),
        ...(titleSource ? { titleSource } : {}),
        ...(createdAt > 0 ? { createdAt } : {}),
        lastActivityAt,
        ...(archived && !working ? { archived: true } : {}),
      },
    };
  }));
  return rows.filter((row): row is AgyNativeSession => row !== null);
}

const AGY_TITLE_HEAD_BYTES = 64 * 1024;
const AGY_TITLE_HEAD_MAX_BYTES = 256 * 1024;
const firstUserTitleCache = new Map<string, { mtimeMs: number; size: number; title: string }>();

function extractFirstUserTitleFromChunk(raw: string): string | undefined {
  for (const line of raw.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed.startsWith("{")) continue;
    let parsed: AgyRecord;
    try {
      parsed = agyRecord(JSON.parse(trimmed));
    } catch {
      continue;
    }
    if (parsed.type !== "USER_INPUT") continue;
    const text = agyUserText(agyString(parsed.content));
    const title = firstUserPromptTitle(text);
    if (title) return title;
  }
  return undefined;
}

/** Reads the head of an AGY transcript to derive a fallback title from the first user prompt.
 * Cached by (mtimeMs, size) and bounded so discovery never loads full transcripts. */
export async function agyFirstUserTitle(
  transcript: string,
  info?: { mtimeMs: number; size: number } | null,
): Promise<string> {
  if (!transcript) return "";
  const statInfo = info ?? await lstat(transcript).catch(() => null);
  if (!statInfo || statInfo.size <= 0) {
    firstUserTitleCache.delete(transcript);
    return "";
  }
  const cached = firstUserTitleCache.get(transcript);
  if (cached && cached.mtimeMs === statInfo.mtimeMs && cached.size === statInfo.size) {
    return cached.title;
  }
  let handle: Awaited<ReturnType<typeof open>> | undefined;
  let title = "";
  try {
    handle = await open(transcript, "r");
    for (const limit of [AGY_TITLE_HEAD_BYTES, AGY_TITLE_HEAD_MAX_BYTES]) {
      const length = Math.min(statInfo.size, limit);
      const buf = Buffer.alloc(length);
      let read = 0;
      while (read < length) {
        const { bytesRead } = await handle.read(buf, read, length - read, read);
        if (bytesRead === 0) break;
        read += bytesRead;
      }
      const chunk = buf.toString("utf8", 0, read);
      const found = extractFirstUserTitleFromChunk(chunk);
      if (found) {
        title = found;
        break;
      }
      if (length >= statInfo.size) break;
    }
  } catch {
    title = "";
  } finally {
    await handle?.close().catch(() => {});
  }
  if (firstUserTitleCache.size > 4000) firstUserTitleCache.clear();
  firstUserTitleCache.set(transcript, { mtimeMs: statInfo.mtimeMs, size: statInfo.size, title });
  return title;
}

const archivedCache = new Map<string, { mtimeMs: number; archived: boolean }>();

/** Reads `annotations/<id>.pbtxt` to check whether Antigravity has archived this conversation. */
export async function isAgyArchived(dir: string, id: string): Promise<boolean> {
  if (!isAgyId(id)) return false;
  const file = path.join(dir, "annotations", `${id}.pbtxt`);
  try {
    const info = await lstat(file);
    if (!info.isFile()) {
      archivedCache.delete(file);
      return false;
    }
    const cached = archivedCache.get(file);
    if (cached && cached.mtimeMs === info.mtimeMs) return cached.archived;
    const raw = await readFile(file, "utf8");
    const archived = /\barchived\s*:\s*true\b/i.test(raw);
    if (archivedCache.size > 4000) archivedCache.clear();
    archivedCache.set(file, { mtimeMs: info.mtimeMs, archived });
    return archived;
  } catch {
    archivedCache.delete(file);
    return false;
  }
}

/** Updates `archived` in `annotations/<id>.pbtxt` natively so Antigravity Desktop / CLI stay in sync. */
export async function setAgyArchived(dir: string, id: string, archived: boolean): Promise<void> {
  if (!isAgyId(id)) throw new Error("invalid Antigravity conversation id");
  const annDir = path.join(dir, "annotations");
  const file = path.join(annDir, `${id}.pbtxt`);
  archivedCache.delete(file);
  let raw = "";
  try {
    raw = await readFile(file, "utf8");
  } catch {
    raw = "";
  }
  const cleaned = raw
    .replace(/\barchived\s*:\s*(?:true|false)\b/gi, "")
    .replace(/\barchival_status_timestamp\s*:\s*\{[^}]*\}/gi, "")
    .replace(/[ \t]+\n/g, "\n")
    .replace(/\n{2,}/g, "\n")
    .trim();
  const next = archived
    ? [
      `archived:true`,
      `archival_status_timestamp:{seconds:${Math.floor(Date.now() / 1000)}}`,
      cleaned,
    ].filter(Boolean).join("\n") + "\n"
    : (cleaned ? cleaned + "\n" : "");
  await mkdir(annDir, { recursive: true });
  const tmp = `${file}.nexbot-${process.pid}-${Date.now()}.tmp`;
  await writeFile(tmp, next, "utf8");
  await rename(tmp, file);
}

/** Permanently deletes a local Antigravity conversation (transcript, protobuf, annotations, summary row & cache entries). */
export async function deleteAgyConversation(dir: string, id: string): Promise<void> {
  if (!isAgyId(id)) throw new Error("invalid Antigravity conversation id");
  await Promise.all([
    rm(path.join(dir, "conversations", `${id}.pb`), { force: true }),
    rm(path.join(dir, "annotations", `${id}.pbtxt`), { force: true }),
    rm(path.join(dir, "brain", id), { recursive: true, force: true }),
  ]);
  const dbPath = path.join(dir, "conversation_summaries.db");
  const dbStat = await lstat(dbPath).catch((error) => {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return null;
    throw error;
  });
  if (dbStat?.isFile()) {
    let db: DatabaseSync | undefined;
    try {
      db = new DatabaseSync(dbPath);
      db.exec("PRAGMA busy_timeout = 5000");
      db.prepare("DELETE FROM conversation_summaries WHERE conversation_id = ?").run(id);
    } catch (error) {
      if (!String(error).includes("no such table")) throw error;
    } finally {
      db?.close();
    }
  }
  const metaFile = path.join(dir, "cache", "conversation_metadata.json");
  const meta = await agyJson(metaFile, (error) => { throw error; });
  if (meta.conversations && typeof meta.conversations === "object" && !Array.isArray(meta.conversations) && id in (meta.conversations as AgyRecord)) {
    const nextConvs = { ...(meta.conversations as AgyRecord) };
    delete nextConvs[id];
    const tmp = `${metaFile}.nexbot-${process.pid}-${Date.now()}.tmp`;
    await writeFile(tmp, JSON.stringify({ ...meta, conversations: nextConvs }), "utf8");
    await rename(tmp, metaFile);
  }
  const lastFile = path.join(dir, "cache", "last_conversations.json");
  const last = await agyJson(lastFile, (error) => { throw error; });
  const matchingKeys = Object.entries(last).filter(([, value]) => value === id).map(([k]) => k);
  if (matchingKeys.length) {
    const nextLast = { ...last };
    for (const k of matchingKeys) delete nextLast[k];
    const tmp = `${lastFile}.nexbot-${process.pid}-${Date.now()}.tmp`;
    await writeFile(tmp, JSON.stringify(nextLast), "utf8");
    await rename(tmp, lastFile);
  }
}

export interface AgyWriters {
  sessions: Set<string>;
  unknown: boolean;
  /** Explicit CLI writer PIDs keyed by lowercase conversation id (device-only, never sent to Core). */
  pidsBySession?: Map<string, number[]>;
}

/** Presence files can outlive their owner. Windows denies a read while the App
 * holds the lock. On macOS lsof lists open handles in the presence directory. */
export async function agyDesktopWriters(dir: string, platform: NodeJS.Platform): Promise<AgyWriters> {
  const presence = path.join(dir, "presence");
  const sessions = new Set<string>();
  try {
    const names = (await readdir(presence)).filter(name => name.endsWith(".lock") && isAgyId(name.slice(0, -5)));
    if (!names.length) return { sessions, unknown: false };
    if (platform === "win32") {
      await Promise.all(names.map(async name => {
        try {
          const file = await open(path.join(presence, name), "r");
          try { await file.read(Buffer.alloc(1), 0, 1, 0); } finally { await file.close(); }
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code !== "ENOENT") sessions.add(name.slice(0, -5).toLowerCase());
        }
      }));
      return { sessions, unknown: false };
    }
    return await new Promise<AgyWriters>(resolve => {
      execFile(platform === "darwin" ? "/usr/sbin/lsof" : "lsof", ["-nP", "-Fn", "+d", presence], { timeout: 3000 }, (error, stdout, stderr) => {
        for (const line of stdout.split("\n")) {
          if (!line.startsWith("n")) continue;
          const file = path.basename(line.slice(1));
          if (file.endsWith(".lock") && isAgyId(file.slice(0, -5))) sessions.add(file.slice(0, -5).toLowerCase());
        }
        // lsof exits 1 with no diagnostics when none of the files are open.
        resolve({ sessions, unknown: !!error && (error.code !== 1 || !!stderr.trim()) });
      });
    });
  } catch {
    return { sessions, unknown: true };
  }
}

/** A CLI without an explicit conversation flag may have opened any session via /resume. */
export async function agyWriters(platform: NodeJS.Platform, ownedPids: ReadonlySet<number>, run: CommandRunner = defaultRunner): Promise<AgyWriters> {
  const file = platform === "win32" ? "powershell.exe" : "ps";
  const script = "Get-CimInstance Win32_Process -Filter \"Name='agy.exe'\" -ErrorAction Stop | ForEach-Object { '{0} {1} {2}' -f $_.ProcessId,$_.ParentProcessId,$_.CommandLine }";
  const args = platform === "win32" ? ["-NoProfile", "-NonInteractive", "-Command", script] : ["-axo", "pid=,ppid=,command="];
  const result = await run(file, args, { timeoutMs: 3500 });
  const sessions = new Set<string>();
  const pidsBySession = new Map<string, number[]>();
  let unknown = result.code !== 0;
  for (const line of result.stdout.split(/\r?\n/)) {
    const match = /^\s*(\d+)\s+(\d+)\s*(.*)$/.exec(line);
    if (!match || ownedPids.has(Number(match[1])) || ownedPids.has(Number(match[2]))) continue;
    const pid = Number(match[1]);
    const command = match[3];
    const argv = /^(?:"[^"]*(?:[/\\])?agy(?:\.exe)?"|(?:[^"]*[/\\])?agy(?:\.exe)?)(?:\s+(.*))?$/i.exec(command);
    if (!argv && platform !== "win32") continue;
    const tail = argv?.[1]?.trim() ?? "";
    if (NON_WRITERS.has(tail.split(/\s+/, 1)[0])) continue;
    const id = /(?:^|\s)(?:--conversation|--resume|-r)(?:\s+|=)["']?([\w-]+)/.exec(tail)?.[1];
    if (isAgyId(id)) {
      const key = id.toLowerCase();
      sessions.add(key);
      if (Number.isInteger(pid) && pid > 1) {
        const list = pidsBySession.get(key) ?? [];
        if (!list.includes(pid)) list.push(pid);
        pidsBySession.set(key, list);
      }
    } else unknown = true;
  }
  return { sessions, unknown, pidsBySession };
}

const AGY_QUOTE_MARKER = /@\[Quote\]/gi;
const AGY_MENTION_INTRO = /^The user has mentioned some items in the form @\[ITEM\]\./;
const AGY_MENTION_ITEM = /^@\[([^\]]+)\]\s+is\s+(?:a|an)\s+\[([^\]]+)\]:\s*$/;
const AGY_METADATA_SECTION = /^(?:The user(?:'s)?\s+(?:has\s+|is\s+|current\s+|marked\s+)|Active Document:|Open Documents:|Current |Workspace )/;
const AGY_METADATA_HARD_SECTION = /^The user has (?:uploaded \d+ image|marked this task with \/)/;

function extractAgyQuotes(metadataBlocks: readonly string[]): string[] {
  const quotes: string[] = [];
  for (const raw of metadataBlocks) {
    const lines = raw.replace(/\r\n?/g, "\n").split("\n");
    const intro = lines.findIndex((line) => AGY_MENTION_INTRO.test(line));
    if (intro < 0) continue;
    let currentKind: string | null = null;
    let buf: string[] = [];
    const flush = () => {
      if (currentKind === "quote") {
        while (buf.length && buf[buf.length - 1].trim() === "") buf.pop();
        const text = buf.join("\n").trim();
        if (text) quotes.push(text);
      }
      currentKind = null;
      buf = [];
    };
    for (let i = intro + 1; i < lines.length; i++) {
      const line = lines[i];
      const item = AGY_MENTION_ITEM.exec(line);
      if (item) {
        flush();
        currentKind = item[1].trim().toLowerCase();
        continue;
      }
      if (currentKind === null) {
        if (line.trim() === "") continue;
        break;
      }
      if (
        AGY_METADATA_HARD_SECTION.test(line) ||
        (buf.length > 0 && buf[buf.length - 1].trim() === "" && AGY_METADATA_SECTION.test(line))
      ) {
        flush();
        break;
      }
      buf.push(line);
    }
    flush();
  }
  return quotes;
}

function formatAgyReplyBlock(quote: string): string {
  const quotedLines = quote.split("\n").map((line) => (line ? `> ${line}` : ">")).join("\n");
  return `<!-- reply -->\n${quotedLines}`;
}

/** Resolves AGY's `@[Quote]` placeholders using the ordered `[Text Block]` excerpts from
 * `<ADDITIONAL_METADATA>`, emitting canonical reply blocks so clients render the quoted text. */
function inlineAgyQuotes(prompt: string, metadataBlocks: readonly string[]): string {
  if (!/@\[Quote\]/i.test(prompt) || metadataBlocks.length === 0) return prompt;
  const quotes = extractAgyQuotes(metadataBlocks);
  if (quotes.length === 0) return prompt;
  const normalized = prompt.replace(/\r\n?/g, "\n");
  const chunks: string[] = [];
  let cursor = 0;
  let resolved = 0;
  for (const match of normalized.matchAll(AGY_QUOTE_MARKER)) {
    if (resolved >= quotes.length) break;
    const index = match.index ?? 0;
    let before = normalized.slice(cursor, index);
    if (cursor > 0) before = before.replace(/^[ \t]+/, "");
    before = before.replace(/[ \t]+$/, "").replace(/^\n+|\n+$/g, "");
    if (before) chunks.push(before);
    chunks.push(formatAgyReplyBlock(quotes[resolved++]));
    cursor = index + match[0].length;
  }
  let tail = normalized.slice(cursor);
  if (cursor > 0) tail = tail.replace(/^[ \t]+/, "");
  tail = tail.replace(/^\n+/, "");
  if (tail.trim()) chunks.push(tail.replace(/\n+$/, ""));
  return chunks.length ? chunks.join("\n\n") : prompt;
}

/** Only AGY's whole input envelope is special. Literal markup inside a normal message stays intact. */
export function agyUserText(content: string): string {
  const trimmed = content.trim();
  const hasRequest = trimmed.startsWith("<USER_REQUEST>");
  const close = hasRequest ? trimmed.lastIndexOf("</USER_REQUEST>") : -1;
  if (hasRequest && close < 0) return content;
  let rest = hasRequest ? trimmed.slice(close + "</USER_REQUEST>".length).trimStart() : trimmed;
  const metadataBlocks: string[] = [];
  while (rest) {
    const tag = /^<(ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>/.exec(rest);
    if (!tag) return content;
    const endTag = `</${tag[1]}>`;
    const end = rest.indexOf(endTag, tag[0].length);
    if (end < 0) return content;
    if (tag[1] === "ADDITIONAL_METADATA") metadataBlocks.push(rest.slice(tag[0].length, end));
    rest = rest.slice(end + endTag.length).trimStart();
  }
  if (!hasRequest) return "";
  // AGY can put the tags on their own lines. Do not strip indentation inside the prompt.
  const prompt = trimmed.slice("<USER_REQUEST>".length, close).replace(/^\r?\n|\r?\n$/g, "");
  return inlineAgyQuotes(prompt, metadataBlocks);
}

/** Capture the export frontier BEFORE submitting to ACP. A timestamp is not
 * an identity: native timestamps may be rounded, and two prompts can be equal.
 * Read only the last physical line(s), not the whole conversation on each send. */
export async function agyLastStep(dir: string, id: string): Promise<number | undefined> {
  const file = await agyTranscript(dir, id);
  if (!file) return -1;
  const handle = await open(file, "r").catch(() => null);
  if (!handle) return undefined;
  try {
    const { size } = await handle.stat();
    if (!size) return -1;
    let length = Math.min(8192, size);
    for (;;) {
      const buffer = Buffer.alloc(length);
      const { bytesRead } = await handle.read(buffer, 0, length, size - length);
      const lines = buffer.toString("utf8", 0, bytesRead).trimEnd().split("\n");
      if (length === size || lines.length > 1) {
        const step = agyRecord(JSON.parse(lines.at(-1)!)).step_index;
        return typeof step === "number" && Number.isSafeInteger(step) ? step : undefined;
      }
      if (length >= 1024 * 1024) return undefined;
      length = Math.min(length * 2, size);
    }
  } catch {
    return undefined; // concurrent export; use the send time as a conservative fallback
  } finally {
    await handle.close();
  }
}

/** Stride per persisted step_index: persisted items occupy `[base, base+499]`; live overlays occupy `[base+500, base+999]`. */
export const AGY_SEQ_STRIDE = 1000;

/** Stable native step ids and deterministic monotonic `seq` let pagination and incremental sync share one ordering key. */
export function agyRecordItems(value: unknown, fallbackTs = 0): CliItem[] {
  const row = agyRecord(value);
  if (typeof row.step_index !== "number" || !Number.isSafeInteger(row.step_index) || row.step_index < 0) return [];
  const id = `agy:${row.step_index}`;
  const baseSeq = (row.step_index + 1) * AGY_SEQ_STRIDE;
  const ts = parseAgyTimestamp(row.created_at) || fallbackTs;
  const content = row.type === "USER_INPUT" ? agyUserText(agyString(row.content)) : agyString(row.content);
  if (row.type === "USER_INPUT") return content ? [{ ...buildUserItem({ id, ts, text: content }), seq: baseSeq }] : [];
  if (row.type === "ERROR_MESSAGE") {
    const error = agyString(row.error) || content;
    return error ? [{ ...buildNoticeItem({ id, ts, level: "error", text: error }), seq: baseSeq }] : [];
  }
  const canceled = row.status === "CANCELED" || row.status === "CANCELLED";
  const items: CliItem[] = [];
  if (row.type === "PLANNER_RESPONSE") {
    const thinking = agyString(row.thinking);
    if (thinking) items.push({ ...buildThinkingItem({ id: `${id}:thought`, ts, text: thinking }), seq: baseSeq });
    if (content) items.push({ ...buildAssistantItem({ id, ts, text: content }), seq: baseSeq + 1 });
  }
  for (const [index, raw] of agyArray(row.tool_calls).slice(0, 32).entries()) {
    const call = agyRecord(raw);
    const name = clipUnits(agyString(call.name), TOOL_NAME_LIMIT);
    if (!name) continue;
    items.push({
      ...buildToolItem({
        id: `${id}:tool:${index}`, ts, name,
        input: call.args ?? {},
        status: row.status === "ERROR" || canceled ? "error" : row.status === "RUNNING" ? "running" : "ok",
      }),
      seq: baseSeq + 2 + index,
    });
  }
  if (canceled) {
    items.push({ kind: "turn", id: `${id}:aborted`, ts, phase: "aborted", seq: baseSeq + 99 });
  }
  return items;
}

export function agyModelId(value: unknown): string | undefined {
  return isCliModel(value) ? value : undefined;
}
