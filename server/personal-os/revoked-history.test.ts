import {
  existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, utimesSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:net";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it, vi } from "vitest";
import { currentOsUser, deriveScopeKey } from "./cli-agents-node/ownership.ts";
import { ProfileLockManager, UNSCOPED_STOP_LEDGER_REASON, type DesiredStateLedger } from "./daemon-locks.ts";
import { inspectInstallProfilesForHandoff } from "./update-coordinator.ts";
import { recoverRevokedHistory } from "./revoked-history.ts";

const beforeBoot = 1609459200000;
const ft = String((BigInt(beforeBoot) + 11644473600000n) * 10000n);
const oldTime = (file: string) => utimesSync(file, beforeBoot / 1000, beforeBoot / 1000);
let root: string;
afterEach(() => {
  vi.restoreAllMocks();
  if (root && path.dirname(root) === os.tmpdir() && path.basename(root).startsWith("nex-history-")) {
    rmSync(root, { recursive: true, force: true });
  }
});

function fixture(count = 1) {
  root = mkdtempSync(path.join(os.tmpdir(), "nex-history-"));
  const currentProfile = path.join(root, "current"), old = path.join(root, "old");
  const daemon = path.join(old, "daemon");
  mkdirSync(currentProfile);
  mkdirSync(daemon, { recursive: true });
  writeFileSync(path.join(daemon, "session.bin"), "preserve session");
  const locks = new ProfileLockManager(old);
  const dirs: string[] = [];
  for (let i = 1; i <= count; i++) {
    const dir = path.join(old, "devices", String(i).repeat(64), "node");
    dirs.push(dir);
    mkdirSync(dir, { recursive: true });
    const scope = deriveScopeKey({ osUser: currentOsUser(), profileDir: dir,
      origin: "https://example.invalid", workspaceCoreId: "core", deviceId: "device" }, "win32");
    const node = new DatabaseSync(path.join(dir, "node.db"));
    node.exec("CREATE TABLE node_bindings (core_origin, core_id, device_id, created_at);" +
      "INSERT INTO node_bindings VALUES ('https://example.invalid','core','device',100);" +
      "CREATE TABLE node_calls (status, finished_at); INSERT INTO node_calls VALUES ('succeeded',101)");
    node.close();
    const cli = new DatabaseSync(path.join(dir, "cli-agents.db"));
    cli.exec("CREATE TABLE hc_endpoint_locks (owner_pid); CREATE TABLE pending_gone_requests (id);" +
      "CREATE TABLE ops (status, created_at); CREATE TABLE hc_endpoints (scope_key, socket, registered_at);" +
      "CREATE TABLE launch_provenance (launch_id, scope_key, origin_source, created_at, ended_at, pid, process_create_time);" +
      "CREATE TABLE terminals (scope_key,origin_source,created_at,ended_at,launch_id);" +
      "INSERT INTO terminals VALUES (NULL,'scanned',100,NULL,NULL)");
    cli.prepare("INSERT INTO hc_endpoints VALUES (?,?,100)").run(scope.scopeKey, "\\\\.\\pipe\\nexbot-hc-" + scope.endpointHash);
    cli.prepare("INSERT INTO launch_provenance VALUES ('l',?,'launched',?,NULL,?,?)").run(scope.scopeKey, beforeBoot, 2147483644, ft);
    cli.close();
    oldTime(path.join(dir, "node.db"));
    oldTime(path.join(dir, "cli-agents.db"));
  }
  const state: DesiredStateLedger = {
    version: 1, desiredState: "stopping", targetStopState: "revoked", commandSeq: 24, loginGeneration: 1,
    tokenVersion: 1, scopeKey: null, pendingCleanup: [], cleanupCompletedSeq: 23, cleanupOutcome: "partial_unknown",
    unverifiedTargets: dirs.map(id => ({ id, kind: "scope_unverifiable", reason: UNSCOPED_STOP_LEDGER_REASON })),
    updatedAt: beforeBoot, updatedByPid: 2000, reason: "cleanup_only_partial_unknown",
  };
  const save = (data: unknown) => {
    writeFileSync(locks.desiredStatePath, JSON.stringify(data));
    oldTime(locks.desiredStatePath);
  };
  save(state);
  const listProfilesStrict = () => ({ ok: true, profiles: [currentProfile, old] });
  const options = { listProfilesStrict, currentProfile, stillCurrent: () => true };
  return { state, old, daemon, locks, options, save, dirs, file: locks.desiredStatePath };
}

// Exercise the production CIM/pipe probes on Windows, using only disposable
// profiles. No installed client, real session or real task DB is involved.
describe.runIf(process.platform === "win32")("Windows revoked history", () => {
  it("closes only the old stop after a cold boot and preserves the active profile and all databases", async () => {
    const f = fixture(3);
    const current = new ProfileLockManager(f.options.currentProfile);
    const lock = await current.acquireRuntimeLock();
    try {
      const original = readFileSync(f.file);
      const dbs = f.dirs.flatMap(d => ["node.db", "cli-agents.db"].map(n => path.join(d, n)));
      const bytes = dbs.map(p => readFileSync(p));
      expect(await inspectInstallProfilesForHandoff(f.options)).toMatchObject({ reason: "profile_scope_unverified" });
      expect(readFileSync(f.file)).toEqual(original);
      expect(await recoverRevokedHistory(f.options)).toBe(true);
      expect(f.locks.readDesiredState()).toMatchObject({ desiredState: "revoked", commandSeq: 24, cleanupCompletedSeq: 24,
        scopeKey: null, cleanupOutcome: "verified", unverifiedTargets: [] });
      expect(await inspectInstallProfilesForHandoff(f.options)).toMatchObject({ canProceed: true, allIdle: false });
      expect((await current.inspectRuntimeLock()).active).toBe(true);
      expect(dbs.map(p => readFileSync(p))).toEqual(bytes);
      expect(readFileSync(path.join(f.daemon, "session.bin"), "utf8")).toBe("preserve session");
      const audit = path.join(f.daemon, "revocation-audit");
      expect(readFileSync(path.join(audit, readdirSync(audit)[0]))).toEqual(original);
      const verified = readFileSync(f.file);
      expect(await recoverRevokedHistory(f.options)).toBe(false);
      expect(readFileSync(f.file)).toEqual(verified);
    } finally { lock.release(); }
  }, 30000);

  it("rejects incomplete, mixed, filtered or non-revocation records without writing", async () => {
    const f = fixture();
    for (const change of [
      { targetStopState: "logged_out" }, { targetStopState: "stopped_by_user" }, { scopeKey: "other" },
      { stopCondition: { loginGeneration: 1, tokenVersion: 1 } }, { clearSessionTarget: { mode: "all" } },
      { pendingCleanup: [{}] }, { unverifiedTargets: [...f.state.unverifiedTargets, {}] },
      { unverifiedTargets: [...f.state.unverifiedTargets, { id: "x", kind: "agy", reason: "busy" }] },
      { unverifiedTargets: f.state.unverifiedTargets.concat(f.state.unverifiedTargets) },
      { cleanupCompletedSeq: 5 }, { unknown: true },
    ]) {
      f.save({ ...f.state, ...change });
      const before = readFileSync(f.file);
      expect(await recoverRevokedHistory(f.options)).toBe(false);
      expect(readFileSync(f.file)).toEqual(before);
    }
    expect(existsSync(path.join(f.daemon, "revocation-audit"))).toBe(false);
  });

  it("rejects missing evidence, junctions, WAL, changed login, incomplete registry and active historical runtime", async () => {
    const f = fixture();
    const held = await f.locks.acquireRuntimeLock();
    try { expect(await recoverRevokedHistory(f.options)).toBe(false); } finally { held.release(); }
    expect(await recoverRevokedHistory({ ...f.options, stillCurrent: () => false })).toBe(false);
    expect(await recoverRevokedHistory({ ...f.options, currentProfile: f.old })).toBe(false);
    expect(await recoverRevokedHistory({ ...f.options, listProfilesStrict: () => ({ ok: false, profiles: [] }) })).toBe(false);
    const wal = path.join(f.dirs[0], "node.db-wal");
    writeFileSync(wal, "pending");
    expect(await recoverRevokedHistory(f.options)).toBe(false);
    rmSync(wal);
    symlinkSync(f.options.currentProfile, path.join(f.old, "devices", "a".repeat(64)), "junction");
    expect(await recoverRevokedHistory(f.options)).toBe(false);
    expect(f.locks.readDesiredState()).toEqual(f.state);
  }, 15000);

  it.each([
    ["PID reused or live", "cli-agents.db", "UPDATE launch_provenance SET pid=" + process.pid],
    ["foreign scope", "cli-agents.db", "UPDATE launch_provenance SET scope_key='foreign'"],
    ["unverified process", "cli-agents.db", "UPDATE launch_provenance SET process_create_time=NULL"],
    ["live operation", "cli-agents.db", "INSERT INTO ops VALUES ('running',100)"],
    ["endpoint lock", "cli-agents.db", "INSERT INTO hc_endpoint_locks VALUES (42)"],
    ["node work", "node.db", "INSERT INTO node_calls VALUES ('running',NULL)"],
  ])("does not finalize with %s", async (_reason, name, sql) => {
    const f = fixture();
    const file = path.join(f.dirs[0], name);
    const db = new DatabaseSync(file);
    db.exec(sql);
    db.close();
    oldTime(file);
    expect(await recoverRevokedHistory(f.options)).toBe(false);
    expect(f.locks.readDesiredState()).toEqual(f.state);
  }, 15000);

  it("cannot recover a stop from this boot or when system evidence is missing", async () => {
    const f = fixture();
    f.save({ ...f.state, updatedAt: Date.now() });
    expect(await recoverRevokedHistory(f.options)).toBe(false);
    f.save(f.state);
    vi.stubEnv("SystemRoot", "");
    try { expect(await recoverRevokedHistory(f.options)).toBe(false); }
    finally { vi.unstubAllEnvs(); }
    expect(f.locks.readDesiredState()).toEqual(f.state);
  }, 15000);

  it("refuses a live named pipe without connecting to its owner", async () => {
    const f = fixture();
    const db = new DatabaseSync(path.join(f.dirs[0], "cli-agents.db"));
    const pipe = String(db.prepare("SELECT socket FROM hc_endpoints").get()?.socket);
    db.close();
    const connected = vi.fn();
    const server = createServer(connected);
    try {
      await new Promise<void>((resolve, reject) => server.once("error", reject).listen(pipe, resolve));
      expect(await recoverRevokedHistory(f.options)).toBe(false);
      expect(connected).not.toHaveBeenCalled();
      expect(f.locks.readDesiredState()).toEqual(f.state);
    } finally { server.close(); }
  }, 15000);

  it.each(["new-login", "new-stop", "new-work", "registry", "bad-backup", "control-lock"])(
    "does not overwrite a concurrent change or a failed safeguard (%s)", async reason => {
      const f = fixture();
      const original = ProfileLockManager.prototype.recordCleanupProgress;
      let reachedCommit = false;
      vi.spyOn(ProfileLockManager.prototype, "recordCleanupProgress").mockImplementationOnce(async function (
        this: ProfileLockManager, ...args: Parameters<typeof original>
      ) {
        reachedCommit = true;
        if (reason === "control-lock") return f.locks.withControlLock(() => original.apply(this, args));
        if (reason === "new-login") f.options.stillCurrent = () => false;
        if (reason === "new-stop") f.save({ ...f.state, commandSeq: 25 });
        if (reason === "registry") f.options.listProfilesStrict = () => ({ ok: true, profiles: [f.old] });
        if (reason === "bad-backup") writeFileSync(path.join(f.daemon, "revocation-audit"), "not a directory");
        if (reason === "new-work") {
          const db = new DatabaseSync(path.join(f.dirs[0], "cli-agents.db"));
          db.exec("INSERT INTO ops VALUES ('running', 100)");
          db.close();
        }
        return original.apply(this, args);
      });
      expect(await recoverRevokedHistory(f.options)).toBe(false);
      expect(reachedCommit).toBe(true);
      expect(f.locks.readDesiredState()).toEqual(reason === "new-stop" ? { ...f.state, commandSeq: 25 } : f.state);
      expect((await f.locks.inspectRuntimeLock()).active).toBe(false);
    }, 20000,
  );
});
