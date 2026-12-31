// Local native-session caller identity resolution for external harnesses
// (Claude Code, Codex, AGY, ZCode).
//
// Security boundaries:
// - Device-local only: OS PIDs, process names, and creation times never cross to Core.
// - Designed to prevent cross-session mix-ups and accidental dispatch from unrelated shells
//   or managed/worker sessions (not a security boundary against a malicious same-OS-user process).
// - Never trusts a caller-supplied `ref`, `native`, executable name, or `CODEX_SESSION_ID`.
// - Never reads or logs process argv/command lines (only OS image basename via Win32_Process.Name / ps comm=).
// - Never guesses a session from `cwd` alone or caches thread identity across calls.
// - On-demand short cache so routine discovery scans pay zero cost; fails closed if process lookup fails.
import { cliRef, isCliNativeId, type CliSessionRef } from "../../../shared/cli-agents.ts";
import type { LocalSession } from "./items.ts";
import { defaultRunner, sameProcessStart, type CommandRunner } from "./liveness.ts";
import { strictSameProcessStart } from "./ownership.ts";

export const NATIVE_CALLER_SOURCES = ["cli", "codex-mcp", "codex-hook", "claude-hook"] as const;
export type NativeCallerSource = (typeof NATIVE_CALLER_SOURCES)[number];

/** Public lead collaboration commands available from native CLI / Codex MCP sessions.
 * Worker-only commands (`task`, `ask`, `report`, `escalate`, `note`) and non-team commands
 * (`secret`, `todo`, `kb`, `memory`, `linux`) are intentionally excluded. `board` is shared
 * by both lead (including native lead) and active worker sessions. */
export const NATIVE_PUBLIC_TEAM_COMMANDS: ReadonlySet<string> = new Set([
  "devices",
  "wake",
  "guide",
  "agents",
  "models",
  "start",
  "send",
  "status",
  "pool",
  "park",
  "inbox",
  "reply",
  "approve",
  "read",
  "stop",
  "decide",
  "done",
  "board",
]);

/** Internal prompt-hook commands (never exposed as CLI subcommands or MCP tools). */
export const NATIVE_HOOK_TEAM_COMMANDS: ReadonlySet<string> = new Set([
  "pull",
  "pull-ack",
]);

/** Native collaboration commands that mutate Core state (must preserve uncertain/unknown on mid-flight loss). */
export const NATIVE_MUTATING_TEAM_COMMANDS: ReadonlySet<string> = new Set([
  "start",
  "send",
  "reply",
  "approve",
  "stop",
  "park",
  "decide",
  "done",
  "pull-ack",
]);

export function isNativeMutatingCommand(command: string, args?: Record<string, unknown>): boolean {
  return NATIVE_MUTATING_TEAM_COMMANDS.has(command) ||
    (command === "board" && args?.action !== "read") ||
    (command === "pool" && args?.action !== "list");
}

export function isAllowedNativeCommand(source: NativeCallerSource, command: string): boolean {
  if (source === "codex-hook" || source === "claude-hook") {
    return NATIVE_HOOK_TEAM_COMMANDS.has(command);
  }
  return NATIVE_PUBLIC_TEAM_COMMANDS.has(command);
}

export interface NativeCallerHints {
  /** Codex 0.177.3 per-thread id (`CODEX_THREAD_ID`, MCP `params._meta.threadId`, or hook `session_id`).
   * Never `CODEX_SESSION_ID` (shared root across sub-threads). */
  codexThreadId?: string;
  /** Claude session id (`CLAUDE_CODE_SESSION_ID` or hook `session_id`), always cross-checked against PID + `procStart`. */
  claudeSessionId?: string;
}

export interface NativeCallerEvidence {
  source: NativeCallerSource;
  pid: number;
  ppid: number;
  cwd?: string;
  hints?: NativeCallerHints;
}

export interface ProcessTableEntry {
  pid: number;
  ppid: number;
  createTime: string;
  /** OS executable basename from the platform process table (NEVER argv, NEVER caller-supplied). */
  name?: string;
}

const CODEX_HOST_NAMES: ReadonlySet<string> = new Set([
  "codex",
  "codex-cli",
  "codex-tui",
  "codex-desktop",
  "codex-server",
  "codex-app-server",
  "codex-app-serve", // Linux 15-char TASK_COMM_LEN truncation of codex-app-server
  "codex-exec-server",
  "codex-exec-serv", // Linux 15-char TASK_COMM_LEN truncation of codex-exec-server
]);
const CODEX_ARCH_BINARY_RE = /^codex-(?:x86_64|aarch64|arm64)(?:-[a-z0-9._-]+)?$/;

/** Checks whether an OS-reported executable basename belongs to a known Codex CLI / app-server / exec-server host. */
export function isCodexHostProcessName(rawName: string | undefined): boolean {
  if (typeof rawName !== "string") return false;
  const trimmed = rawName.trim();
  if (!trimmed) return false;
  const base = trimmed.split(/[\\/]/).pop()?.toLowerCase() ?? "";
  const stem = base.endsWith(".exe") ? base.slice(0, -4) : base;
  return CODEX_HOST_NAMES.has(stem) || CODEX_ARCH_BINARY_RE.test(stem);
}

/** Read-only POSIX process snapshot (`pid`, `ppid`, UTC `lstart`, executable `comm` — never argv). */
export async function snapshotPosixNativeProcesses(run: CommandRunner = defaultRunner): Promise<Map<number, ProcessTableEntry> | null> {
  const env = { ...process.env, LC_ALL: "C", TZ: "UTC" };
  const out = await run("ps", ["-eo", "pid=,ppid=,lstart=,comm="], { timeoutMs: 3000, env });
  if (out.code !== 0) return null;
  const table = new Map<number, ProcessTableEntry>();
  for (const line of out.stdout.split(/\r?\n/)) {
    const match = /^\s*(\d+)\s+(\d+)\s+([A-Z][a-z]{2}\s+[A-Z][a-z]{2}\s+\d{1,2}\s+\d{2}:\d{2}:\d{2}\s+\d{4})(?:\s+(.*?))?\s*$/.exec(line);
    if (!match) continue;
    const pid = Number(match[1]);
    const ppid = Number(match[2]);
    const createTime = match[3]!.replace(/\s+/g, " ");
    const name = match[4]?.trim() || undefined;
    if (!Number.isInteger(pid) || pid <= 1) continue;
    table.set(pid, { pid, ppid, createTime, ...(name ? { name } : {}) });
  }
  return table;
}

/** Read-only Windows process snapshot (`ProcessId`, `ParentProcessId`, UTC FILETIME, image `Name` — never `CommandLine`). */
export async function snapshotWindowsNativeProcesses(run: CommandRunner = defaultRunner): Promise<Map<number, ProcessTableEntry> | null> {
  const script =
    "Get-CimInstance Win32_Process | ForEach-Object { " +
    "if ($_.CreationDate) { ($_.ProcessId, $_.ParentProcessId, $_.CreationDate.ToFileTimeUtc(), $_.Name) -join [char]9 } }";
  const out = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], { timeoutMs: 5000 });
  if (out.code !== 0) return null;
  const table = new Map<number, ProcessTableEntry>();
  for (const line of out.stdout.split(/\r?\n/)) {
    if (!line.trim()) continue;
    const parts = line.split("\t");
    if (parts.length < 4) continue;
    const pid = Number(parts[0]!.trim());
    const ppid = Number(parts[1]!.trim());
    const createTime = parts[2]!.trim();
    const name = parts.slice(3).join("\t").trim() || undefined;
    if (!Number.isInteger(pid) || pid <= 1 || !Number.isInteger(ppid) || ppid < 0 || !/^\d{10,}$/.test(createTime)) continue;
    table.set(pid, { pid, ppid, createTime, ...(name ? { name } : {}) });
  }
  return table;
}

export type ProcessTableSnapshot = ReadonlyMap<number, ProcessTableEntry>;
export type ProcessTableReader = () => Promise<ProcessTableSnapshot | null>;

export interface ManagedProcessInfo {
  pid: number;
  createTime?: string | null;
}

export interface NativeIdentityContext {
  localRows: () => LocalSession[];
  localRow: (ref: CliSessionRef) => LocalSession | null;
  /** Forces at most one discovery refresh on a soft miss. */
  refreshDiscovery: () => Promise<void>;
  /** Must remain true across every async boundary (same link, scope, and native token epoch). */
  isStillValid: () => boolean;
  /** Excludes NexBot-managed sessions (terminals, managed AGY, managed ZCode host). */
  isManagedSession: (ref: CliSessionRef, row: LocalSession) => boolean;
  /** Excludes collaboration worker sessions. */
  isWorkerSession: (ref: CliSessionRef) => boolean;
  /** Live NexBot-managed process PIDs whose descendants must never use the native entry. */
  managedProcesses: () => readonly ManagedProcessInfo[];
  /** Live owner PID from `thread-writer-locks/<id>.lock` when readable, else null (e.g. Windows EBUSY or shared daemon). */
  codexWriterPid: (home: string, threadId: string) => number | null;
  processTableForPid: (pid: number) => Promise<ProcessTableSnapshot | null>;
}

export type NativeIdentityResult =
  | { ok: true; ref: CliSessionRef }
  | { ok: false; error: string };

const MAX_ANCESTOR_HOPS = 12;
const DEFAULT_SNAPSHOT_TTL_MS = 2000;
const LINK_CHANGED_ERROR = "NexBot 连接或登录状态已变更，请求未发出。";

function isRec(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Strictly parses and whitelists native caller evidence; drops/rejects forged `ref` or malformed IDs. */
export function parseNativeCallerEvidence(value: unknown): NativeCallerEvidence | null {
  if (!isRec(value)) return null;
  if (value.ref !== undefined || value.native !== undefined) return null;
  const source = value.source;
  if (typeof source !== "string" || !(NATIVE_CALLER_SOURCES as readonly string[]).includes(source)) return null;
  const pid = value.pid;
  const ppid = value.ppid;
  if (typeof pid !== "number" || !Number.isSafeInteger(pid) || pid <= 1) return null;
  if (typeof ppid !== "number" || !Number.isSafeInteger(ppid) || ppid < 0) return null;

  let cwd: string | undefined;
  if (value.cwd !== undefined) {
    if (typeof value.cwd !== "string" || value.cwd.length > 4096) return null;
    if (value.cwd.trim()) cwd = value.cwd;
  }

  let hints: NativeCallerHints | undefined;
  if (value.hints !== undefined) {
    if (!isRec(value.hints)) return null;
    if (value.hints.ref !== undefined || value.hints.native !== undefined) return null;
    const parsedHints: NativeCallerHints = {};
    if (value.hints.codexThreadId !== undefined) {
      if (typeof value.hints.codexThreadId !== "string") return null;
      const trimmed = value.hints.codexThreadId.trim();
      if (trimmed) {
        if (!isCliNativeId(trimmed)) return null;
        parsedHints.codexThreadId = trimmed;
      }
    }
    if (value.hints.claudeSessionId !== undefined) {
      if (typeof value.hints.claudeSessionId !== "string") return null;
      const trimmed = value.hints.claudeSessionId.trim();
      if (trimmed) {
        if (!isCliNativeId(trimmed)) return null;
        parsedHints.claudeSessionId = trimmed;
      }
    }
    if (parsedHints.codexThreadId || parsedHints.claudeSessionId) hints = parsedHints;
  }

  return {
    source: source as NativeCallerSource,
    pid,
    ppid,
    ...(cwd !== undefined ? { cwd } : {}),
    ...(hints !== undefined ? { hints } : {}),
  };
}

/** On-demand process table cache for native caller identity verification (independent of `ownership.ts` kill snapshots).
 * Never invoked by routine discovery scans; short TTL accelerates persistent MCP / pull->pull-ack calls. */
export class ProcessTableCache {
  private readonly platform: NodeJS.Platform;
  private readonly run?: CommandRunner;
  private readonly reader?: ProcessTableReader;
  private readonly ttlMs: number;
  private readonly now: () => number;
  private cached: { at: number; table: ProcessTableSnapshot } | null = null;
  private inFlight: Promise<ProcessTableSnapshot | null> | null = null;

  constructor(options: {
    platform?: NodeJS.Platform;
    run?: CommandRunner;
    reader?: ProcessTableReader;
    ttlMs?: number;
    now?: () => number;
  } = {}) {
    this.platform = options.platform ?? process.platform;
    this.run = options.run;
    this.reader = options.reader;
    this.ttlMs = options.ttlMs ?? DEFAULT_SNAPSHOT_TTL_MS;
    this.now = options.now ?? Date.now;
  }

  clear(): void {
    this.cached = null;
  }

  private async fetch(): Promise<ProcessTableSnapshot | null> {
    if (this.inFlight) return this.inFlight;
    const job = (async (): Promise<ProcessTableSnapshot | null> => {
      try {
        const table = this.reader
          ? await this.reader()
          : this.platform === "win32"
            ? await snapshotWindowsNativeProcesses(this.run)
            : await snapshotPosixNativeProcesses(this.run);
        if (table) {
          this.cached = { at: this.now(), table };
        }
        return table;
      } catch {
        return null;
      }
    })().finally(() => {
      if (this.inFlight === job) this.inFlight = null;
    });
    this.inFlight = job;
    return job;
  }

  /** Returns a process snapshot containing `pid` when alive, refreshing once if a cached/in-flight
   * snapshot predates `pid`. Returns null (fail-closed) when process enumeration fails. */
  async forPid(pid: number): Promise<ProcessTableSnapshot | null> {
    if (this.cached && this.now() - this.cached.at <= this.ttlMs && this.cached.table.has(pid)) {
      return this.cached.table;
    }
    const hadInFlight = this.inFlight !== null;
    const first = await this.fetch();
    if (!first) return null;
    if (first.has(pid) || !hadInFlight) return first;
    // An in-flight snapshot started before `pid` spawned: take one fresh snapshot.
    return await this.fetch();
  }
}

type AttemptOutcome =
  | { kind: "ok"; ref: CliSessionRef }
  | { kind: "reject"; error: string }
  | { kind: "miss"; error: string };

function checkManagedAncestry(
  chain: readonly ProcessTableEntry[],
  managed: readonly ManagedProcessInfo[],
): string | null {
  for (const proc of chain) {
    for (const owned of managed) {
      if (owned.pid !== proc.pid) continue;
      if (owned.createTime && strictSameProcessStart(owned.createTime, proc.createTime) === "mismatch") continue;
      return "当前处于 NexBot 托管会话或工人进程中，禁止通过原生入口调用。";
    }
  }
  return null;
}

function matchesClaudeAncestor(row: LocalSession, ancestorByPid: ReadonlyMap<number, ProcessTableEntry>): boolean {
  if (row.engine !== "claude") return false;
  const local = row.localProcess;
  if (!local || !local.pids.length || !local.procStart) return false;
  for (const pid of local.pids) {
    const anc = ancestorByPid.get(pid);
    if (anc && sameProcessStart(local.procStart, anc.createTime) === "match") return true;
  }
  return false;
}

function matchesManagedClaudeAncestor(row: LocalSession, ancestorByPid: ReadonlyMap<number, ProcessTableEntry>): boolean {
  if (row.engine !== "claude") return false;
  const local = row.localProcess;
  if (!local || !local.pids.length) return false;
  for (const pid of local.pids) {
    const anc = ancestorByPid.get(pid);
    if (!anc) continue;
    // Fail closed for managed/worker denial: reject unless start time explicitly proves PID reuse.
    if (!local.procStart || sameProcessStart(local.procStart, anc.createTime) !== "mismatch") return true;
  }
  return false;
}

function matchesAnyProcessAncestor(row: LocalSession, ancestorByPid: ReadonlyMap<number, ProcessTableEntry>): boolean {
  const local = row.localProcess;
  if (!local || !local.pids.length) return false;
  return local.pids.some((pid) => ancestorByPid.has(pid));
}

function matchesProcessAncestor(row: LocalSession, ancestorByPid: ReadonlyMap<number, ProcessTableEntry>): boolean {
  const local = row.localProcess;
  if (!local || local.sharedPid || !local.pids.length) return false;
  return local.pids.some((pid) => ancestorByPid.has(pid));
}

function checkEligibleRow(
  ref: CliSessionRef,
  row: LocalSession | null,
  ctx: NativeIdentityContext,
): { kind: "ok"; row: LocalSession } | { kind: "reject" | "miss"; error: string } {
  if (!row) {
    return { kind: "miss", error: "未在活跃原生会话中找到当前会话，请确认会话在线后再试。" };
  }
  if (ctx.isWorkerSession(ref)) {
    return { kind: "reject", error: "协作工人不能通过原生入口发起主会话协作操作。" };
  }
  if (ctx.isManagedSession(ref, row)) {
    return { kind: "reject", error: "当前会话属于 NexBot 托管会话，不能通过原生入口冒用。" };
  }
  if (row.archived === true) {
    return { kind: "miss", error: "已归档会话不能发起协作。" };
  }
  if (row.state === "stopped") {
    return { kind: "miss", error: "当前原生会话未处于活跃状态，无法确认会话身份。" };
  }
  return { kind: "ok", row };
}

function checkManagedRowAncestry(
  ancestorByPid: ReadonlyMap<number, ProcessTableEntry>,
  ctx: NativeIdentityContext,
): string | null {
  for (const row of ctx.localRows()) {
    let ref: CliSessionRef;
    try {
      ref = cliRef(row.engine, row.nativeId);
    } catch {
      continue;
    }
    if (!ctx.isManagedSession(ref, row) && !ctx.isWorkerSession(ref)) continue;
    if (row.engine === "claude" && matchesManagedClaudeAncestor(row, ancestorByPid)) {
      return "当前处于 NexBot 托管会话或工人进程中，禁止通过原生入口调用。";
    }
    if ((row.engine === "agy" || row.engine === "zcode" || row.engine === "pi") && matchesAnyProcessAncestor(row, ancestorByPid)) {
      return "当前处于 NexBot 托管会话或工人进程中，禁止通过原生入口调用。";
    }
    if (row.engine === "codex" && row.state !== "stopped") {
      const lockPid = ctx.codexWriterPid(row.configDir, row.nativeId);
      if (lockPid !== null && ancestorByPid.has(lockPid)) {
        return "当前处于 NexBot 托管会话或工人进程中，禁止通过原生入口调用。";
      }
    }
  }
  return null;
}

function collectNonCodexLiveNativeMatches(
  ancestorByPid: ReadonlyMap<number, ProcessTableEntry>,
  ctx: NativeIdentityContext,
): LocalSession[] {
  const hits: LocalSession[] = [];
  for (const row of ctx.localRows()) {
    if (row.engine === "codex" || row.archived === true || row.state === "stopped") continue;
    let ref: CliSessionRef;
    try {
      ref = cliRef(row.engine, row.nativeId);
    } catch {
      continue;
    }
    if (ctx.isManagedSession(ref, row) || ctx.isWorkerSession(ref)) continue;
    if (row.engine === "claude") {
      if (matchesClaudeAncestor(row, ancestorByPid)) hits.push(row);
    } else if (row.engine === "agy" || row.engine === "zcode" || row.engine === "pi") {
      if (matchesProcessAncestor(row, ancestorByPid)) hits.push(row);
    }
  }
  return hits;
}

function hasSharedZcodeAncestor(
  ancestorByPid: ReadonlyMap<number, ProcessTableEntry>,
  ctx: NativeIdentityContext,
): boolean {
  for (const row of ctx.localRows()) {
    if (row.engine !== "zcode") continue;
    const local = row.localProcess;
    if (local?.sharedPid && local.pids.some((pid) => ancestorByPid.has(pid))) return true;
  }
  return false;
}

/** Unified Codex caller verification shared by CLI (`CODEX_THREAD_ID`), MCP (`_meta.threadId`), and hook (`session_id`).
 * Requires either an ancestor matching the live writer-lock PID (when readable) OR positive OS-reported Codex host
 * executable evidence in the ancestor chain (when lock PID is unavailable, e.g. Windows EBUSY or shared daemon). */
function verifyCodexCaller(
  threadId: string,
  ancestors: readonly ProcessTableEntry[],
  ancestorByPid: ReadonlyMap<number, ProcessTableEntry>,
  ctx: NativeIdentityContext,
  nonCodexHits: readonly LocalSession[],
): AttemptOutcome {
  if (nonCodexHits.length > 0 || hasSharedZcodeAncestor(ancestorByPid, ctx)) {
    return { kind: "reject", error: "检测到调用进程属于其他宿主会话，不能匹配 Codex 线程，已拒绝操作。" };
  }
  const ref = cliRef("codex", threadId);
  const eligible = checkEligibleRow(ref, ctx.localRow(ref), ctx);
  if (eligible.kind !== "ok") return eligible;
  const lockPid = ctx.codexWriterPid(eligible.row.configDir, eligible.row.nativeId);
  if (lockPid !== null) {
    if (!ancestorByPid.has(lockPid)) {
      return { kind: "reject", error: "当前调用进程与目标 Codex 线程的本地进程证据不匹配，已拒绝操作。" };
    }
    return { kind: "ok", ref };
  }
  // Writer lock PID unavailable (e.g. Windows exclusive lock EBUSY or shared daemon):
  // require positive Codex host executable evidence from the OS process table (never caller-supplied).
  if (!ancestors.some((entry) => isCodexHostProcessName(entry.name))) {
    return { kind: "reject", error: "未在调用进程链中检测到 Codex 宿主进程，已拒绝操作。" };
  }
  return { kind: "ok", ref };
}

function attemptResolve(
  caller: NativeCallerEvidence,
  ancestors: readonly ProcessTableEntry[],
  ancestorByPid: ReadonlyMap<number, ProcessTableEntry>,
  selfAndAncestorByPid: ReadonlyMap<number, ProcessTableEntry>,
  ctx: NativeIdentityContext,
): AttemptOutcome {
  const managedRowError = checkManagedRowAncestry(selfAndAncestorByPid, ctx);
  if (managedRowError) return { kind: "reject", error: managedRowError };

  // Conflicting engine hints must always be rejected rather than guessed.
  if (caller.hints?.codexThreadId && caller.hints?.claudeSessionId) {
    return { kind: "reject", error: "检测到冲突的会话环境标识（同时存在 Codex 与 Claude 会话 ID），已拒绝操作。" };
  }

  const nonCodexHits = collectNonCodexLiveNativeMatches(ancestorByPid, ctx);

  if (caller.source === "codex-mcp" || caller.source === "codex-hook") {
    if (caller.hints?.claudeSessionId) {
      return { kind: "reject", error: "Codex 入口收到冲突的 Claude 会话标识，已拒绝操作。" };
    }
    const threadId = caller.hints?.codexThreadId;
    if (!threadId) {
      return {
        kind: "reject",
        error: caller.source === "codex-mcp"
          ? "无法确认当前 Codex 会话线程 ID（缺少 _meta.threadId），已拒绝操作。"
          : "无法确认当前 Codex 会话 ID，已拒绝操作。",
      };
    }
    return verifyCodexCaller(threadId, ancestors, ancestorByPid, ctx, nonCodexHits);
  }

  if (caller.source === "claude-hook") {
    if (caller.hints?.codexThreadId) {
      return { kind: "reject", error: "Claude 入口收到冲突的 Codex 线程标识，已拒绝操作。" };
    }
    const sessionId = caller.hints?.claudeSessionId;
    if (!sessionId) {
      return { kind: "reject", error: "无法确认当前 Claude 会话 ID，已拒绝操作。" };
    }
    const ref = cliRef("claude", sessionId);
    const eligible = checkEligibleRow(ref, ctx.localRow(ref), ctx);
    if (eligible.kind !== "ok") return eligible;
    if (!matchesClaudeAncestor(eligible.row, ancestorByPid)) {
      return { kind: "miss", error: "当前调用进程链与目标 Claude 会话的进程身份或启动时间不匹配，已拒绝操作。" };
    }
    return { kind: "ok", ref };
  }

  // source === "cli"
  if (caller.hints?.codexThreadId) {
    return verifyCodexCaller(caller.hints.codexThreadId, ancestors, ancestorByPid, ctx, nonCodexHits);
  }

  if (hasSharedZcodeAncestor(ancestorByPid, ctx)) {
    return { kind: "reject", error: "当前 ZCode 进程同时承载多个会话，无法唯一确定会话身份，已拒绝操作。" };
  }

  // Fallback for CLI without CODEX_THREAD_ID: match strict ancestor PID against Claude/AGY/ZCode
  // or a uniquely owned standalone Codex TUI lock PID (never a shared daemon / desktop process).
  const codexHits: LocalSession[] = [];
  let codexSharedAmbiguous = false;
  for (const row of ctx.localRows()) {
    if (row.engine !== "codex" || row.archived === true || row.state === "stopped") continue;
    let ref: CliSessionRef;
    try {
      ref = cliRef(row.engine, row.nativeId);
    } catch {
      continue;
    }
    if (ctx.isManagedSession(ref, row) || ctx.isWorkerSession(ref)) continue;
    const lockPid = ctx.codexWriterPid(row.configDir, row.nativeId);
    if (lockPid !== null && ancestorByPid.has(lockPid)) {
      if (row.sendVia === "daemon" || row.liveIn === "desktop") codexSharedAmbiguous = true;
      codexHits.push(row);
    }
  }
  if (codexSharedAmbiguous || codexHits.length > 1) {
    return { kind: "reject", error: "共享 Codex 进程下无法仅凭进程确定当前线程，请确认 CODEX_THREAD_ID 或改用 nex_* MCP 工具。" };
  }

  const hits = [...nonCodexHits, ...codexHits];
  if (hits.length === 1) {
    const hit = hits[0]!;
    if (caller.hints?.claudeSessionId && (hit.engine !== "claude" || hit.nativeId !== caller.hints.claudeSessionId)) {
      return { kind: "reject", error: "CLAUDE_CODE_SESSION_ID 与当前进程所属会话不一致，已拒绝操作。" };
    }
    return { kind: "ok", ref: cliRef(hit.engine, hit.nativeId) };
  }
  if (hits.length > 1) {
    return { kind: "reject", error: "当前进程链匹配到多个活跃原生会话，无法唯一确定会话身份，已拒绝操作。" };
  }
  return {
    kind: "miss",
    error: "无法识别当前活跃原生会话（请确认已在 Claude / Codex / AGY / ZCode 活跃会话中运行，且不能仅凭目录猜测；Codex 推荐使用 nex_* MCP 工具）。",
  };
}

/** Resolves and verifies the calling native session against local OS process evidence and discovery.
 * Refreshes discovery at most once on a soft miss; fails closed on any ambiguity, managed ancestry,
 * process enumeration failure, or async link/token invalidation. */
export async function resolveNativeCaller(
  caller: NativeCallerEvidence,
  ctx: NativeIdentityContext,
): Promise<NativeIdentityResult> {
  if (!ctx.isStillValid()) return { ok: false, error: LINK_CHANGED_ERROR };

  const table = await ctx.processTableForPid(caller.pid);
  if (!ctx.isStillValid()) return { ok: false, error: LINK_CHANGED_ERROR };
  if (!table) {
    return { ok: false, error: "无法验证本地调用进程信息，已拒绝原生调用。" };
  }

  const self = table.get(caller.pid);
  if (!self) {
    return { ok: false, error: "无法确认调用进程身份，已拒绝原生调用。" };
  }
  if (caller.ppid > 0 && self.ppid !== caller.ppid) {
    return { ok: false, error: "调用进程父子关系校验失败，已拒绝原生调用。" };
  }

  const ancestors: ProcessTableEntry[] = [];
  const visited = new Set<number>([self.pid]);
  let cursor = self.ppid;
  for (let hop = 0; hop < MAX_ANCESTOR_HOPS; hop += 1) {
    if (!Number.isInteger(cursor) || cursor <= 1 || visited.has(cursor)) break;
    const entry = table.get(cursor);
    if (!entry) break;
    visited.add(cursor);
    ancestors.push(entry);
    cursor = entry.ppid;
  }

  const managedErr = checkManagedAncestry([self, ...ancestors], ctx.managedProcesses());
  if (managedErr) return { ok: false, error: managedErr };

  const ancestorByPid = new Map<number, ProcessTableEntry>(ancestors.map((entry) => [entry.pid, entry]));
  const selfAndAncestorByPid = new Map<number, ProcessTableEntry>([[self.pid, self], ...ancestors.map((entry) => [entry.pid, entry] as const)]);

  const first = attemptResolve(caller, ancestors, ancestorByPid, selfAndAncestorByPid, ctx);
  if (first.kind === "ok") return { ok: true, ref: first.ref };
  if (first.kind === "reject") return { ok: false, error: first.error };

  // Soft miss: refresh discovery at most once, then re-verify link/token and managed ancestry.
  try {
    await ctx.refreshDiscovery();
  } catch {
    // Even if refresh partially fails, re-check current rows before returning the miss error.
  }
  if (!ctx.isStillValid()) return { ok: false, error: LINK_CHANGED_ERROR };

  const managedAfter = checkManagedAncestry([self, ...ancestors], ctx.managedProcesses());
  if (managedAfter) return { ok: false, error: managedAfter };

  const second = attemptResolve(caller, ancestors, ancestorByPid, selfAndAncestorByPid, ctx);
  if (second.kind === "ok") return { ok: true, ref: second.ref };
  return { ok: false, error: second.error };
}
