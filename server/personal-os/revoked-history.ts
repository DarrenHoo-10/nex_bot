// A missing revocation scope can never authorize a sweep. Instead prove that every
// possible local execution predates a cold boot and that the profile stayed idle.
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync, fstatSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync,
  realpathSync, rmdirSync, rmSync, statSync, writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { isDeepStrictEqual, promisify } from "node:util";
import { currentOsUser, deriveScopeKey } from "./cli-agents-node/ownership.ts";
import { ProfileLockManager, UNSCOPED_STOP_LEDGER_REASON, type DesiredStateLedger } from "./daemon-locks.ts";
import { inspectInstallProfilesForHandoff } from "./update-coordinator.ts";

function requireProof(value: unknown): asserts value {
  if (!value) throw new Error("Incomplete proof of historical shutdown");
}

const digest = (bytes: Buffer) => createHash("sha256").update(bytes).digest("hex");
const positive = (n: unknown): n is number => typeof n === "number" && Number.isSafeInteger(n) && n > 0;
const missing = (err: unknown) => (err as NodeJS.ErrnoException)?.code === "ENOENT";

function fileTimeMs(value: unknown) {
  requireProof(typeof value === "string" && /^\d{18}$/.test(value));
  const ms = Number(BigInt(value) / 10_000n) - 11644473600000;
  requireProof(positive(ms));
  return ms;
}

// No command text or path comes from the renderer. CIM is outside control.lock.
// PID 4 survives fast startup. A wall clock change or disagreement between clocks
// must make the barrier more conservative, never turn a delay into proof of exit.
const query = [
  "$ErrorActionPreference='Stop'",
  "$paths = ConvertFrom-Json -InputObject $env:NEX_HISTORY_PATHS",
  "foreach ($p in $paths) { if ([IO.File]::GetAttributes($p) -band [IO.FileAttributes]::ReparsePoint) { throw 'unsafe' } }",
  "$drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($paths[0]))",
  "if ($drive.DriveType -ne 'Fixed') { throw 'drive' }",
  "$boot=(Get-CimInstance Win32_OperatingSystem).LastBootUpTime",
  "$pss=@(Get-CimInstance Win32_Process -Property ProcessId,Name,CreationDate)",
  "$sys=@($pss | Where-Object { $_.ProcessId -eq 4 -and $_.Name -eq 'System' })",
  "if ($sys.Count -ne 1) { throw 'system' }",
  "@{system=$sys[0].CreationDate.ToFileTimeUtc().ToString(); boot=$boot.ToFileTimeUtc().ToString(); pids=@($pss.ProcessId)} | ConvertTo-Json -Compress",
].join("; ");

async function inspectSystem(paths: string[]) {
  const root = process.env.SystemRoot;
  requireProof(root && /^[A-Za-z]:\\/.test(root));
  const { stdout } = await promisify(execFile)(
    path.join(root, "System32", "WindowsPowerShell", "v1.0", "powershell.exe"),
    ["-NoProfile", "-NonInteractive", "-Command", query],
    { timeout: 8000, windowsHide: true, maxBuffer: 1024 * 1024,
      env: { ...process.env, NEX_HISTORY_PATHS: JSON.stringify(paths) } },
  );
  const { system, boot, pids } = JSON.parse(stdout);
  requireProof(Array.isArray(pids) && pids.every((pid) => pid === 0 || positive(pid)) &&
    pids.includes(4) && pids.includes(process.pid) && new Set(pids).size === pids.length);
  const times = [fileTimeMs(system), fileTimeMs(boot), Date.now() - os.uptime() * 1000];
  requireProof(Math.max(...times) - Math.min(...times) <= 600_000);
  return { cutoff: Math.min(...times) - 120_000, pids: new Set<number>(pids) };
}

function checkDirectory(dir: string) {
  const st = lstatSync(dir);
  requireProof(st.isDirectory() && !st.isSymbolicLink() && realpathSync.native(dir).toLowerCase() === dir.toLowerCase());
}

function checkRoot(dir: string) {
  requireProof(/^[a-z]:\\/i.test(dir) && dir === path.resolve(dir));
  const parents: string[] = [];
  for (let p = dir; ; p = path.dirname(p)) {
    checkDirectory(p);
    parents.push(p);
    if (path.dirname(p) === p) return parents;
  }
}

function readFile(file: string) {
  const st = lstatSync(file);
  requireProof(st.isFile() && st.nlink === 1 && !st.isSymbolicLink() && st.size <= 64 * 1024 * 1024);
  const fd = openSync(file, "r");
  try {
    const opened = fstatSync(fd);
    requireProof(opened.nlink === 1 && opened.dev === st.dev && opened.ino === st.ino && opened.size === st.size);
    const bytes = readFileSync(fd);
    requireProof(bytes.length === st.size);
    return { bytes, identity: [st.dev, st.ino, st.mtimeMs, digest(bytes)], mtime: st.mtimeMs };
  } finally { closeSync(fd); }
}

function validateLedger(raw: Buffer, state: DesiredStateLedger, dirs: string[]) {
  // The regular parser filters invalid targets. Compare the unfiltered on-disk
  // record as well, so a malformed obligation cannot disappear in normalization.
  requireProof(isDeepStrictEqual(JSON.parse(raw.toString("utf8")), state) &&
    state.desiredState === "stopping" && state.targetStopState === "revoked" &&
    state.scopeKey === null && state.cleanupOutcome === "partial_unknown" &&
    positive(state.commandSeq) && state.commandSeq === state.cleanupCompletedSeq + 1 &&
    positive(state.loginGeneration) && positive(state.tokenVersion) && positive(state.updatedAt) &&
    !state.pendingCleanup.length && !state.stopCondition && !state.cancelRestore &&
    !state.clearSessionTarget && !state.clearedSessionReceipt && dirs.length > 0 &&
    state.unverifiedTargets.every(t => t.kind === "scope_unverifiable" && t.reason === UNSCOPED_STOP_LEDGER_REASON) &&
    isDeepStrictEqual(state.unverifiedTargets.map(t => t.id).sort(), dirs));
}

// Read SQLite only on a private copy. Even a read-only connection on the
// original can create or change its shared-memory index.
function withSnapshot<T>(file: string, bytes: Buffer, inspect: (db: DatabaseSync) => T) {
  try {
    writeFileSync(file, bytes, { flag: "wx", mode: 0o600 });
    const db = new DatabaseSync(file, { readOnly: true });
    try {
      db.exec("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON");
      requireProof(db.prepare("PRAGMA quick_check").get()?.quick_check === "ok");
      return inspect(db);
    } finally { db.close(); }
  } finally {
    for (const suffix of ["-shm", "-wal", ""]) {
      rmSync(file + suffix, { force: true });
    }
  }
}

type Evidence = { pids: Set<number>; pipes: Set<string>; cutoff: number };

function checkNode(node: string, db: DatabaseSync, cutoff: number) {
  const bindings = db.prepare("SELECT core_origin, core_id, device_id, created_at FROM node_bindings").all();
  requireProof(bindings.length === 1);
  const { core_origin, core_id, device_id, created_at } = bindings[0];
  requireProof(typeof core_origin === "string" && core_origin.trim() && typeof core_id === "string" && core_id.trim() &&
    typeof device_id === "string" && device_id.trim() && positive(created_at) && created_at < cutoff);
  requireProof(!db.prepare("SELECT 1 FROM node_calls WHERE status IS NULL OR status NOT IN ('succeeded','failed') OR finished_at IS NULL OR finished_at <= 0 OR finished_at >= ? LIMIT 1").get(cutoff));
  return deriveScopeKey({ osUser: currentOsUser(), profileDir: node, origin: core_origin,
    workspaceCoreId: core_id, deviceId: device_id }, "win32");
}

function checkCli(db: DatabaseSync, scope: ReturnType<typeof deriveScopeKey>, facts: Evidence) {
  const { scopeKey, endpointHash } = scope;
  const { cutoff } = facts;
  const pipe = "\\\\.\\pipe\\nexbot-hc-" + endpointHash;
  facts.pipes.add(pipe);
  for (const t of ["hc_endpoint_locks", "pending_gone_requests"]) requireProof(!db.prepare("SELECT 1 FROM " + t + " LIMIT 1").get());
  requireProof(!db.prepare("SELECT 1 FROM ops WHERE status IS NULL OR status NOT IN ('succeeded','failed') OR created_at IS NULL OR created_at <= 0 OR created_at >= ? LIMIT 1").get(cutoff));
  for (const row of db.prepare("SELECT scope_key, socket, registered_at FROM hc_endpoints").all()) {
    requireProof(row.scope_key === scopeKey && row.socket === pipe &&
      positive(row.registered_at) && row.registered_at < cutoff);
  }
  const launches = new Set<string>();
  for (const row of db.prepare("SELECT launch_id, scope_key, origin_source, created_at, ended_at, pid, process_create_time FROM launch_provenance").all()) {
    requireProof(row.scope_key === scopeKey && row.origin_source === "launched" &&
      typeof row.launch_id === "string" && row.launch_id && positive(row.created_at) && row.created_at < cutoff);
    launches.add(row.launch_id);
    if (row.ended_at !== null) {
      requireProof(positive(row.ended_at) && row.ended_at < cutoff);
    } else {
      requireProof(positive(row.pid) && row.pid > 4 && row.pid <= 0x7fffffff && fileTimeMs(row.process_create_time) < cutoff);
      facts.pids.add(row.pid);
    }
  }
  // Scanned/legacy terminal history is not authority to touch a process.
  for (const row of db.prepare("SELECT scope_key, origin_source, created_at, ended_at, launch_id FROM terminals").all()) {
    requireProof(positive(row.created_at) && row.created_at < cutoff &&
      (row.ended_at === null || (positive(row.ended_at) && row.ended_at < cutoff)));
    if (row.origin_source === "launched") {
      requireProof(row.scope_key === scopeKey && typeof row.launch_id === "string" && launches.has(row.launch_id));
    } else {
      requireProof((row.origin_source === null || row.origin_source === "scanned") && !row.scope_key && !row.launch_id);
    }
  }
}

function verifyGone(facts: Evidence) {
  const names = new Set(readdirSync("\\\\.\\pipe\\").map(n => n.toLowerCase()));
  for (const pipe of facts.pipes) {
    requireProof(!names.has(path.win32.basename(pipe).toLowerCase()));
    try { statSync(pipe); } catch (err) { if (missing(err)) continue; throw err; }
    throw new Error("Live historical pipe");
  }
  for (const pid of facts.pids) {
    // Signal zero is a pure existence probe. Refuse even a reused PID.
    try { process.kill(pid, 0); } catch (err) {
      if ((err as NodeJS.ErrnoException).code === "ESRCH") continue;
      throw err;
    }
    throw new Error("Live historical PID");
  }
}

function inventory(locks: ProfileLockManager) {
  const devices = path.join(locks.profileDir, "devices");
  const paths = [...checkRoot(locks.profileDir), locks.daemonDir, devices];
  checkDirectory(locks.daemonDir);
  checkDirectory(devices);
  const dirs = readdirSync(devices).sort().map(name => {
    requireProof(/^[a-f0-9]{64}$/.test(name));
    const folder = path.join(devices, name);
    const node = path.join(folder, "node");
    for (const dir of [folder, node]) { checkDirectory(dir); paths.push(dir); }
    return node;
  });
  const files = [locks.desiredStatePath];
  for (const dir of dirs) {
    for (const db of ["node.db", "cli-agents.db"]) {
      const file = path.join(dir, db);
      files.push(file);
      for (const suffix of ["-wal", "-shm", "-journal"]) {
        const candidate = file + suffix;
        const st = lstatSync(candidate, { throwIfNoEntry: false });
        if (!st) continue;
        requireProof(suffix !== "-journal" && (suffix !== "-wal" || st.size === 0));
        files.push(candidate);
      }
    }
  }
  return { dirs, files, paths: paths.concat(files) };
}

function backup(locks: ProfileLockManager, seq: number, raw: Buffer) {
  const dir = path.join(locks.daemonDir, "revocation-audit");
  if (!lstatSync(dir, { throwIfNoEntry: false })) mkdirSync(dir, { mode: 0o700 });
  checkDirectory(dir);
  const file = path.join(dir, String(seq) + "-" + digest(raw) + ".json");
  if (!lstatSync(file, { throwIfNoEntry: false })) {
    writeFileSync(file, raw, { flag: "wx", mode: 0o600, flush: true });
  }
  requireProof(readFile(file).bytes.equals(raw));
}

type Registry = () => { ok: boolean; profiles: string[] };

export async function recoverRevokedHistory(options: {
  listProfilesStrict: Registry; currentProfile: string; stillCurrent: () => boolean;
}): Promise<boolean> {
  if (process.platform !== "win32") return false;
  try {
    const listed = options.listProfilesStrict();
    if (!listed.ok || !listed.profiles.includes(options.currentProfile)) return false;
    const inspection = await inspectInstallProfilesForHandoff({ listProfilesStrict: () => listed });
    const dir = inspection.blockedProfileDir;
    if (!dir || inspection.reason !== "profile_scope_unverified" || !options.stillCurrent()) return false;
    const current = path.resolve(options.currentProfile).toLowerCase();
    const target = dir.toLowerCase();
    if (current === target) return false;
    for (const profile of listed.profiles) {
      checkRoot(profile);
      const other = profile.toLowerCase();
      if (other !== target && (other.startsWith(target + path.sep) || target.startsWith(other + path.sep))) return false;
    }
    const locks = new ProfileLockManager(dir);
    const tree = inventory(locks);
    const raw = readFile(locks.desiredStatePath).bytes;
    const state = locks.readDesiredState();
    validateLedger(raw, state, tree.dirs);
    if ((await locks.inspectRuntimeLock()).active) return false;
    const system = await inspectSystem(tree.paths);
    if (state.updatedAt >= system.cutoff || !options.stillCurrent()) return false;

    const runtime = await locks.acquireRuntimeLock({ timeoutMs: 0 });
    try {
      const facts: Evidence = { pids: new Set(), pipes: new Set(), cutoff: system.cutoff };
      const identities = new Map<string, unknown>();
      const repeat = () => {
        requireProof(options.stillCurrent() && isDeepStrictEqual(options.listProfilesStrict(), listed) &&
          isDeepStrictEqual(inventory(locks), tree) && readFile(locks.desiredStatePath).bytes.equals(raw));
      };
      repeat();
      const tmp = mkdtempSync(path.join(locks.daemonDir, ".history-"));
      try {
        let scope: ReturnType<typeof deriveScopeKey> | undefined;
        for (const file of tree.files) {
          const info = readFile(file);
          requireProof(info.mtime > 0 && info.mtime < system.cutoff);
          identities.set(file, info.identity);
          const name = path.basename(file);
          if (name === "node.db") {
            scope = withSnapshot(path.join(tmp, name), info.bytes, db => checkNode(path.dirname(file), db, system.cutoff));
          } else if (name === "cli-agents.db") {
            const provenScope = scope;
            requireProof(provenScope);
            withSnapshot(path.join(tmp, name), info.bytes, db => checkCli(db, provenScope, facts));
            scope = undefined;
          }
        }
      } finally { rmdirSync(tmp); }

      for (const pid of facts.pids) requireProof(!system.pids.has(pid));
      verifyGone(facts);
      const result = await locks.recordCleanupProgress(runtime, state.commandSeq, {
        phase: "verified", reason: "revoked_history_verified_after_boot",
        beforeVerify(locked) {
          requireProof(isDeepStrictEqual(locked, state));
          repeat();
          backup(locks, state.commandSeq, raw);
          for (const [file, identity] of identities) requireProof(isDeepStrictEqual(readFile(file).identity, identity));
          verifyGone(facts);
          repeat();
        },
      });
      return result.stage === "cleanup_verified" && result.ledger.desiredState === "revoked";
    } finally { runtime.release(); }
  } catch {
    // A failure is never permission to continue an install. No paths cross IPC.
    return false;
  }
}
