// Device-only evidence. Neither the transcript nor any part of a credential
// belongs in a team receipt. A Core timestamp alone cannot identify a turn.
import { createHash } from "node:crypto";
import { createReadStream, lstatSync, readFileSync, realpathSync, statSync } from "node:fs";
import { open } from "node:fs/promises";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { CliSessionRef } from "../../../shared/cli-agents.ts";
import type { ResolvedAccount } from "./accounts.ts";
import { latestDb } from "./codex-app-db.ts";
import { gitRunner } from "./device-git.ts";
import { codexWriterPid, defaultRunner } from "./liveness.ts";
import { OPS_RETENTION_MS } from "./local-store.ts";

function digest(fields: unknown): string {
  return createHash("sha256").update(JSON.stringify(fields)).digest("hex");
}

function directory(dir: string): string {
  const name = realpathSync.native(dir);
  const entry = statSync(name, { bigint: true });
  if (!entry.isDirectory() || !entry.ino) throw new Error("No directory identity");
  return digest([name, String(entry.dev), String(entry.ino), String(entry.birthtimeNs)]);
}

/** Match the effective login too. The built-in account id survives logout
 * and a different user's login. Do not persist any native account data. */
export function workerContext(account: ResolvedAccount, cwd: string, leadRef?: CliSessionRef, loginHome = account.effectiveDir): string {
  const { row, effectiveDir } = account;
  if (row.engine !== "codex" || (!row.team && !row.isDefault)) throw new Error("Account unavailable");
  let login: string | undefined;
  if (!row.api) {
    // The login belongs to the original account. The worker directory is
    // independently bound below, and can contain a link to that login.
    const file = path.join(loginHome, "auth.json");
    const info = lstatSync(file);
    if (!info.isFile() || info.size > 1024 * 1024) throw new Error("Unknown login");
    const auth = JSON.parse(readFileSync(file, "utf8"));
    if (!auth.tokens?.account_id && !auth.OPENAI_API_KEY && !auth.access_token) throw new Error("Unknown login");
    // An organization account id may be shared by several logins. Prefer a
    // conservative refusal after credential rotation over inheriting a new user.
    login = digest(auth);
  }
  return digest([row.id, row.createdAt, row.updatedAt, row.api, login, directory(effectiveDir), directory(cwd), leadRef]);
}

export interface WorkerLaunch {
  ref: CliSessionRef;
  launchId: string;
  runId: string;
  bindingId: string;
  context: string;
  since: number;
  fileId: string;
  offset: number;
  stoppedStamp?: string;
}

/** Unlike a delivery seal this identity stays stable while Codex appends. */
export function rolloutIdentity(file: string): string {
  const info = lstatSync(file, { bigint: true });
  if (!info.isFile() || !info.ino) throw new Error("Invalid rollout");
  return digest([realpathSync.native(file), info.dev, info.ino, info.birthtimeNs].map(String));
}

interface Repository {
  identity: string;
  head: string;
  dirty?: string;
}

/** Never check out, reset, clean or create a worktree to make a match. */
export async function workerRepository(cwd: string, previous?: Repository, env?: NodeJS.ProcessEnv): Promise<Repository> {
  const isolated = Object.fromEntries(Object.entries(env ?? {}).filter(([key]) => !/^GIT_/i.test(key)));
  const run = gitRunner({ env: isolated, timeoutMs: 4000 });
  const raw = await run(cwd, ["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir",
    "--absolute-git-dir", "HEAD", "--abbrev-ref", "HEAD"]);
  const parts = raw.trimEnd().split(/\r?\n/);
  const [root, common, gitDir, head, branch] = parts;
  if (parts.length !== 5 || !root || !common || !gitDir || !branch || !head || !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(head)) {
    throw new Error("Unknown repository");
  }
  const identity = digest([directory(cwd), directory(root), directory(common), directory(gitDir), branch]);
  if (previous) {
    if (previous.identity !== identity || !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(previous.head)) throw new Error("Different worktree");
    if (head !== previous.head) await run(cwd, ["merge-base", "--is-ancestor", previous.head, head]);
  }
  const status = async () => run(cwd, ["-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false", "status",
    "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all", "--ignore-submodules=none"]);
  const changes = await status();
  if (!changes) return { identity, head };
  // A shared worktree can already contain accepted work from this run.
  // Preserve both index and working-copy differences. Like DeviceGit, never
  // open arbitrary untracked files or follow symlinks to fingerprint them.
  if (previous && (!previous.dirty || previous.head !== head)) throw new Error("New changes");
  const entries = changes.split("\0").filter(Boolean);
  if (entries.length > 500 || changes.includes("\uFFFD")) throw new Error("Unverifiable worktree");
  const metadata = entries.map(entry => {
    const name = entry.slice(3);
    if (entry[1] === "D" || entry.startsWith("D ")) return null;
    const info = lstatSync(path.join(root, name), { bigint: true });
    if (!info.isFile() || !info.ino) throw new Error("Unsupported file");
    return [info.dev, info.ino, info.size, info.mtimeNs, info.ctimeNs].map(String);
  });
  const diff = ["diff", "--binary", "--no-ext-diff", "--no-textconv", "--no-renames"];
  const [index, work] = await Promise.all([run(cwd, [...diff, "--cached", "HEAD", "--"]), run(cwd, [...diff, "--"])]);
  const dirty = digest([changes, metadata, index, work]);
  if ((previous && previous.dirty !== dirty) || await status() !== changes) throw new Error("Changed worktree");
  return { identity, head, dirty };
}

// On Windows a live Codex lock can be read-exclusive (EBUSY). Query only
// the owner of that exact file via Restart Manager. No restart or shutdown
// operation, and no path interpolation into executable source.
const WINDOWS_LOCK_OWNER = String.raw`
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ThreadLock {
  [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
  struct ProcessInfo {
    public uint pid;
    public System.Runtime.InteropServices.ComTypes.FILETIME start;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst=256)] public string app;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst=64)] public string service;
    public uint type, status, session, restartable;
  }
  [DllImport("rstrtmgr.dll", CharSet=CharSet.Unicode)] static extern int RmStartSession(out uint session, uint flags, System.Text.StringBuilder key);
  [DllImport("rstrtmgr.dll", CharSet=CharSet.Unicode)] static extern int RmRegisterResources(uint session, uint count, string[] files, uint apps, IntPtr processes, uint services, IntPtr names);
  [DllImport("rstrtmgr.dll")] static extern int RmGetList(uint session, out uint needed, ref uint count, [Out] ProcessInfo[] owners, out uint reasons);
  [DllImport("rstrtmgr.dll")] static extern int RmEndSession(uint session);
  public static uint Owner(string file) {
    uint session, needed, count=1, reasons;
    if (RmStartSession(out session, 0, new System.Text.StringBuilder(33)) != 0) return 0;
    try {
      if (RmRegisterResources(session, 1, new string[] {file}, 0, IntPtr.Zero, 0, IntPtr.Zero) != 0) return 0;
      var owners = new ProcessInfo[1];
      return RmGetList(session, out needed, ref count, owners, out reasons) == 0 && count == 1 ? owners[0].pid : 0;
    } finally { RmEndSession(session); }
  }
}
'@
[ThreadLock]::Owner($env:NEXBOT_THREAD_LOCK)
`;

export async function threadWriter(home: string, id: string): Promise<number | null> {
  if (!/^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i.test(id)) return null;
  const pid = codexWriterPid(home, id);
  if (pid || process.platform !== "win32") return pid;
  const lock = path.join(home, "thread-writer-locks", id + ".lock");
  try {
    const entry = lstatSync(lock);
    if (!entry.isFile() || entry.size > 4096) return null;
    readFileSync(lock);
    return null;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "EBUSY") return null;
  }
  if (!process.env.SystemRoot) return null;
  const shell = path.join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  const result = await defaultRunner(shell, ["-NoProfile", "-NonInteractive", "-Command", WINDOWS_LOCK_OWNER],
    { timeoutMs: 5000, env: { ...process.env, NEXBOT_THREAD_LOCK: lock } });
  const owner = Number(result.stdout.trim());
  return !result.code && Number.isSafeInteger(owner) && owner > 1 ? owner : null;
}

/** The native file must not change during inspection, while waiting for
 * account/terminal setup, or between the last preflight and writer handoff. */
export function rolloutStamp(file: string): string {
  const info = lstatSync(file, { bigint: true });
  if (!info.isFile() || !info.ino || !info.size) throw new Error("Invalid rollout");
  return digest([realpathSync.native(file), info.dev, info.ino, info.size, info.mtimeNs, info.ctimeNs].map(String));
}

export interface WorkerDelivery {
  launchId: string;
  context: string;
  turnId: string;
  endedAt: number;
  activityAt: number;
  repository: Repository;
  stamp: string;
  hash: string;
}

async function fileHash(file: string): Promise<string> {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest("hex");
}

/** Codex looks threads up by id. Require its native index to point to
 * precisely the rollout we observed, including after a device restart. */
async function checkNativeIndex(home: string, nativeId: string, file: string, cwd: string, turnId: string): Promise<void> {
  const relative = path.relative(realpathSync.native(path.join(home, "sessions")), realpathSync.native(file));
  if (!relative || relative.startsWith("..") || path.isAbsolute(relative)) throw new Error("Unexpected rollout location");
  const state = await latestDb(home, "state", error => { throw error; });
  if (!state) throw new Error("Missing Codex index");
  const db = new DatabaseSync(state, { readOnly: true });
  try {
    const row = db.prepare("SELECT rollout_path, cwd, archived FROM threads WHERE id=?").get(nativeId);
    if (!row || row.archived !== 0 || typeof row.rollout_path !== "string" || typeof row.cwd !== "string" ||
        realpathSync.native(row.rollout_path) !== realpathSync.native(file) || directory(row.cwd) !== directory(cwd)) {
      throw new Error("Different Codex thread");
    }
  } finally { db.close(); }
  const history = await latestDb(home, "thread_history", error => { throw error; });
  if (!history) return;
  const turns = new DatabaseSync(history, { readOnly: true });
  try {
    const last = turns.prepare("SELECT turn_id, status FROM thread_turns WHERE thread_id=? ORDER BY rollout_ordinal DESC LIMIT 1").get(nativeId);
    if (last && (last.turn_id !== turnId || last.status !== "completed")) throw new Error("Different Codex turn");
  } finally { turns.close(); }
}

export async function sealDelivery(file: string, nativeId: string, cwd: string, reportOffset: number, turnId: string, endedAt: number) {
  const stamp = rolloutStamp(file);
  let activityAt = endedAt;
  const handle = await open(file, "r");
  try {
    const { size } = await handle.stat();
    const limit = 4 * 1024 * 1024;
    if (reportOffset <= 0 || reportOffset >= size || size - reportOffset > limit) throw new Error("Unknown report boundary");
    const head = Buffer.alloc(Math.min(limit, reportOffset));
    const tail = Buffer.alloc(size - reportOffset);
    if ((await handle.read(head, 0, head.length, 0)).bytesRead !== head.length ||
        (await handle.read(tail, 0, tail.length, reportOffset)).bytesRead !== tail.length ||
        head.indexOf(10) < 0 || tail.at(-1) !== 10) throw new Error("Incomplete rollout");
    const first = JSON.parse(head.subarray(0, head.indexOf(10)).toString());
    if (first.type !== "session_meta" || first.payload?.id !== nativeId || first.payload.originator !== "nexbot" ||
        first.payload.forked_from_id || directory(first.payload.cwd) !== directory(cwd)) throw new Error("Not a managed thread");
    // Look backwards from the exact byte captured at the Core ACK. Reading
    // the current tail asynchronously can race a fast final turn marker.
    const start = reportOffset - head.length;
    if (start && (await handle.read(head, 0, head.length, start)).bytesRead !== head.length) throw new Error("Missing turn");
    if (head.at(-1) !== 10) throw new Error("Incomplete report boundary");
    const before = head.toString().trimEnd().split("\n");
    if (start) before.shift();
    let reporting = false;
    for (let i = before.length - 1; i >= 0; i--) {
      const { type, payload } = JSON.parse(before[i]);
      if (type !== "event_msg") continue;
      if (["task_complete", "turn_complete", "turn_aborted"].includes(payload?.type)) break;
      if (["task_started", "turn_started"].includes(payload?.type)) {
        reporting = payload.turn_id === turnId;
        break;
      }
    }
    if (!reporting) throw new Error("Report outside delivery turn");
    let complete = false;
    for (const line of tail.toString().trimEnd().split("\n")) {
      const { type, payload, timestamp } = JSON.parse(line);
      if (type === "event_msg" && payload?.type === "token_count") {
        if (complete && Number.isFinite(Date.parse(timestamp))) activityAt = Date.parse(timestamp);
        continue;
      }
      if (complete || type === "session_meta" || payload?.role === "user" || payload?.item?.role === "user" ||
          ["userMessage", "user_message"].includes(payload?.item?.type) ||
          ["user_message", "task_started", "turn_started", "turn_aborted", "error"].includes(payload?.type)) {
        throw new Error("Conversation advanced");
      }
      if (type === "event_msg" && ["task_complete", "turn_complete"].includes(payload?.type)) {
        if (payload.turn_id !== turnId || Date.parse(timestamp) !== endedAt || payload.error ||
            (payload.status && payload.status !== "completed")) throw new Error("Different delivery");
        complete = true;
      }
    }
    if (!complete) throw new Error("Turn not completed");
  } finally { await handle.close(); }
  const hash = await fileHash(file);
  if (rolloutStamp(file) !== stamp) throw new Error("Unstable rollout");
  return { stamp, hash, activityAt };
}

export async function verifyDelivery(delivery: WorkerDelivery, file: string, home: string, nativeId: string, cwd: string,
  checkpointAt: number, env?: NodeJS.ProcessEnv): Promise<void> {
  // Core may have stored the earlier report activity before the final
  // task_complete was flushed. Only the exact sealed bytes can bridge that gap.
  if (checkpointAt <= 0 || checkpointAt > delivery.activityAt || rolloutStamp(file) !== delivery.stamp) throw new Error("Changed checkpoint");
  await Promise.all([
    checkNativeIndex(home, nativeId, file, cwd, delivery.turnId),
    workerRepository(cwd, delivery.repository, env),
    fileHash(file).then(hash => { if (hash !== delivery.hash) throw new Error("Changed rollout"); }),
  ]);
  if (rolloutStamp(file) !== delivery.stamp) throw new Error("Unstable rollout");
}

/** Use the device's existing SQLite database so a checkpoint can be
 * consumed atomically against the latest managed launch, also across processes.
 * Keep connections short-lived so bridge shutdown never has another handle to drain. */
export class WorkerCheckpoints {
  constructor(private readonly file: string) {
    this.use(db => {
      db.exec("CREATE TABLE IF NOT EXISTS codex_worker_deliveries (" +
        "scope_key TEXT NOT NULL, ref TEXT NOT NULL, run_id TEXT NOT NULL, launch_id TEXT NOT NULL, " +
        "delivery TEXT NOT NULL, saved_at INTEGER NOT NULL, consumed_at INTEGER, PRIMARY KEY(scope_key,ref)) STRICT");
      db.exec("CREATE TABLE IF NOT EXISTS codex_worker_launches (" +
        "scope_key TEXT NOT NULL, ref TEXT NOT NULL, launch_id TEXT NOT NULL, evidence TEXT NOT NULL, " +
        "PRIMARY KEY(scope_key,ref)) STRICT");
      db.prepare("DELETE FROM codex_worker_deliveries WHERE saved_at<?").run(Date.now() - OPS_RETENTION_MS);
    });
  }

  private use<T>(work: (db: DatabaseSync) => T): T {
    if (!lstatSync(this.file).isFile()) throw new Error("Invalid local store");
    const db = new DatabaseSync(this.file);
    try {
      db.exec("PRAGMA busy_timeout=500");
      return work(db);
    } finally { db.close(); }
  }

  /** Only a verified HC receipt can establish a binding. A restarted bridge
   * cannot infer a launch from the active token for a reused session key. */
  bind(scope: string, launch: WorkerLaunch): void {
    this.use(db => {
      const inserted = db.prepare("INSERT OR REPLACE INTO codex_worker_launches SELECT ?,?,?,? FROM launch_provenance " +
        "WHERE scope_key=? AND launch_id=? AND engine='codex' AND native_id=? AND origin_source='launched' " +
        "AND ended_at IS NULL AND pid IS NOT NULL AND process_create_time IS NOT NULL")
        .run(scope, launch.ref, launch.launchId, JSON.stringify(launch), scope, launch.launchId, launch.ref.slice("codex:".length));
      if (inserted.changes !== 1) throw new Error("Worker launch changed");
    });
  }

  launches(scope: string): Map<CliSessionRef, WorkerLaunch> {
    return this.use(db => {
      const records = db.prepare("SELECT b.ref,b.launch_id,b.evidence,l.ended_at FROM codex_worker_launches b " +
        "JOIN launch_provenance l ON l.scope_key=b.scope_key AND l.launch_id=b.launch_id AND b.ref='codex:'||l.native_id " +
        "WHERE b.scope_key=? AND l.engine='codex' AND l.origin_source='launched' AND NOT EXISTS " +
        "(SELECT 1 FROM launch_provenance n WHERE n.engine=l.engine AND n.native_id=l.native_id AND n.rowid>l.rowid)").all(scope);
      const launches = new Map<CliSessionRef, WorkerLaunch>();
      for (const record of records) {
        const launch = JSON.parse(String(record.evidence)) as WorkerLaunch;
        if (launch.launchId === record.launch_id && launch.ref === record.ref && launch.bindingId &&
            (record.ended_at === null ? !launch.stoppedStamp : !!launch.stoppedStamp)) launches.set(launch.ref, launch);
      }
      return launches;
    });
  }

  stopped(scope: string, launch: WorkerLaunch): void {
    this.use(db => db.prepare("UPDATE codex_worker_launches SET evidence=? WHERE scope_key=? AND ref=? AND launch_id=?")
      .run(JSON.stringify(launch), scope, launch.ref, launch.launchId));
  }

  save(scope: string, ref: CliSessionRef, run: string, delivery: WorkerDelivery): void {
    this.use(db => {
      db.prepare("DELETE FROM codex_worker_deliveries WHERE saved_at<?").run(Date.now() - OPS_RETENTION_MS);
      db.prepare("INSERT OR REPLACE INTO codex_worker_deliveries(scope_key,ref,run_id,launch_id,delivery,saved_at) VALUES(?,?,?,?,?,?)")
        .run(scope, ref, run, delivery.launchId, JSON.stringify(delivery), Date.now());
    });
  }

  get(scope: string, ref: CliSessionRef, run: string): WorkerDelivery | null {
    return this.use(db => {
      const record = db.prepare("SELECT delivery FROM codex_worker_deliveries WHERE scope_key=? AND ref=? AND run_id=? " +
        "AND consumed_at IS NULL AND saved_at>=? AND launch_id=(SELECT launch_id FROM launch_provenance WHERE engine='codex' AND native_id=? " +
        "AND origin_source='launched' ORDER BY rowid DESC LIMIT 1)")
        .get(scope, ref, run, Date.now() - OPS_RETENTION_MS, ref.slice("codex:".length));
      return record ? JSON.parse(String(record.delivery)) as WorkerDelivery : null;
    });
  }

  consumed(scope: string, ref: CliSessionRef, run: string): boolean {
    return this.use(db => !!db.prepare("SELECT 1 FROM codex_worker_deliveries WHERE scope_key=? AND ref=? AND run_id=? AND consumed_at IS NOT NULL")
      .get(scope, ref, run));
  }

  consume(scope: string, ref: CliSessionRef, run: string, delivery: WorkerDelivery): boolean {
    return this.use(db => db.prepare("UPDATE codex_worker_deliveries SET consumed_at=? WHERE consumed_at IS NULL AND scope_key=? AND ref=? AND run_id=? " +
      "AND launch_id=? AND delivery=? AND NOT EXISTS (SELECT 1 FROM launch_provenance WHERE engine='codex' " +
      "AND native_id=? AND origin_source='launched' AND (ended_at IS NULL OR rowid>(SELECT rowid FROM launch_provenance WHERE launch_id=?)))")
      .run(Date.now(), scope, ref, run, delivery.launchId, JSON.stringify(delivery), ref.slice("codex:".length), delivery.launchId).changes === 1);
  }

  forget(scope: string, ref: CliSessionRef): void {
    this.use(db => {
      db.prepare("DELETE FROM codex_worker_deliveries WHERE scope_key=? AND ref=?").run(scope, ref);
      db.prepare("DELETE FROM codex_worker_launches WHERE scope_key=? AND ref=?").run(scope, ref);
    });
  }
}
