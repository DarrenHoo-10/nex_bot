import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { CliLocalStore, OPS_RETENTION_MS } from "./local-store.ts";

let dir: string;
const opened: CliLocalStore[] = [];
const open = (file = path.join(dir, "cli-agents.db"), clock?: () => number) => {
  const store = new CliLocalStore(file, clock);
  opened.push(store);
  return store;
};

beforeEach(() => {
  dir = mkdtempSync(path.join(os.tmpdir(), "cli-store-"));
});
afterEach(() => {
  for (const store of opened.splice(0)) store.close();
  rmSync(dir, { recursive: true, force: true });
});

describe("CliLocalStore operations", () => {
  it("persists worker archive discovery hints without changing native state or crossing scopes", () => {
    const ref = "claude:old-worker";
    const store = open();
    store.hintWorkerArchive("one", ref, true);
    expect(store.isArchived(ref)).toBe(false);
    store.close();
    const next = open();
    expect(next.workerArchiveHints("one")).toEqual(new Set([ref]));
    expect(next.workerArchiveHints("two").size).toBe(0);
    next.hintWorkerArchive("one", ref, false);
    expect(next.workerArchiveHints("one").size).toBe(0);
  });

  it("claims an opId once and replays its stored reply", () => {
    const store = open();
    expect(store.beginOp("op-1", "send")).toEqual({ state: "new" });
    expect(store.beginOp("op-1", "send")).toEqual({ state: "running", op: "send" });
    store.finishOp("op-1", { ok: true, result: { turn: 3, started: true } });
    expect(store.beginOp("op-1", "send")).toEqual({ state: "done", op: "send", reply: { ok: true, result: { turn: 3, started: true } } });
    store.beginOp("op-2", "start");
    store.finishOp("op-2", { ok: false, error: { code: "busy", message: "x" } });
    expect(store.opEntry("op-2")).toMatchObject({ state: "done", reply: { ok: false, error: { code: "busy" } } });
    expect(store.opEntry("missing")).toBeNull();
  });

  it("fails an operation that was still running when the process died", () => {
    const file = path.join(dir, "cli-agents.db");
    const first = open(file);
    first.beginOp("op-1", "continue");
    first.close();
    const second = open(file);
    expect(second.opEntry("op-1")).toMatchObject({ state: "done", reply: { ok: false, error: { code: "unknown" } } });
  });

  it("forgets a running operation so a re-send runs again", () => {
    const store = open();
    store.beginOp("op-1", "send");
    store.forgetOp("op-1");
    expect(store.beginOp("op-1", "send")).toEqual({ state: "new" });
    store.finishOp("op-1", { ok: true, result: {} });
    store.forgetOp("op-1");
    expect(store.opEntry("op-1")).toMatchObject({ state: "done" });
  });

  it("prunes operations older than the retention", () => {
    let now = 1_000_000;
    const store = open(path.join(dir, "a.db"), () => now);
    store.beginOp("old", "send");
    store.finishOp("old", { ok: true, result: {} });
    now += OPS_RETENTION_MS + 1;
    store.beginOp("new", "send");
    expect(store.pruneOps()).toBe(1);
    expect(store.opEntry("old")).toBeNull();
    expect(store.opCount()).toBe(1);
  });
});

describe("CliLocalStore terminals", () => {
  it("records terminals, learns a native id and notes how they ended", () => {
    const store = open();
    store.upsertTerminal({ address: "t-1", engine: "codex", nativeId: "pending", cwd: "/work", createdAt: 5 });
    store.upsertTerminal({ address: "t-2", engine: "claude", nativeId: "abc", cwd: "/work", createdAt: 6 });
    expect(store.openTerminals().map((row) => row.address)).toEqual(["t-1", "t-2"]);
    store.setNativeId("t-1", "019a-real");
    expect(store.terminal("t-1")).toMatchObject({ nativeId: "019a-real", endedAt: null });
    store.endTerminal("t-1", 3);
    expect(store.terminal("t-1")).toMatchObject({ exitCode: 3 });
    expect(store.terminal("t-1")?.endedAt).not.toBeNull();
    expect(store.openTerminals().map((row) => row.address)).toEqual(["t-2"]);
    expect(store.terminal("none")).toBeNull();
  });

  it("never reuses an old terminal's effort or accepts its late receipt at a recycled address", () => {
    const store = open();
    const row = { address: "t-1", engine: "claude", nativeId: "x", cwd: "/w" };
    store.upsertTerminal({ ...row, instance: "1:42", effort: "xhigh" });
    store.setTerminalEffort(row.address, "1:42", "max");
    expect(store.terminal(row.address)?.effort).toBe("max");
    store.upsertTerminal({ ...row, instance: "2:42" });
    store.setTerminalEffort(row.address, "1:42", "high");
    expect(store.terminal(row.address)?.effort).toBeUndefined();
  });

  it("keeps the first end time when ended twice", () => {
    let now = 10;
    const store = open(path.join(dir, "b.db"), () => now);
    store.upsertTerminal({ address: "t-1", engine: "claude", nativeId: "x", cwd: "/w" });
    store.endTerminal("t-1");
    now = 99;
    store.endTerminal("t-1", 1);
    expect(store.terminal("t-1")).toMatchObject({ endedAt: 10, exitCode: 1 });
  });
});

describe("CliLocalStore scan files", () => {
  it("stores, reads and prunes parse results", () => {
    const store = open();
    store.putScanFile({ path: "/a.jsonl", size: 10, mtimeMs: 20, engine: "claude", nativeId: "a", head: { title: "A" }, updatedAt: 1 });
    store.putScanFile({ path: "/b.jsonl", size: 11, mtimeMs: 21, engine: "codex", nativeId: "b", head: null, updatedAt: 2 });
    store.putScanFile({ path: "/a.jsonl", size: 12, mtimeMs: 22, engine: "claude", nativeId: "a", head: { title: "A2" }, updatedAt: 3 });
    expect(store.scanFile("/a.jsonl")).toMatchObject({ size: 12, head: { title: "A2" } });
    expect(store.pruneScanFiles(["/a.jsonl"])).toBe(1);
    expect(store.scanFile("/b.jsonl")).toBeNull();
  });
});

describe("CliLocalStore persistence", () => {
  it("keeps data across reopen", () => {
    const file = path.join(dir, "cli-agents.db");
    const first = open(file);
    first.upsertTerminal({ address: "t-1", engine: "claude", nativeId: "x", cwd: "/w" });
    first.close();
    expect(open(file).terminal("t-1")).toMatchObject({ engine: "claude", originSource: null, launchId: null });
  });

  it("tracks launch provenance before spawn and never upgrades scanned rows to launched", () => {
    const store = open();
    store.recordLaunchIntent({
      launchId: "launch-1",
      scopeKey: "scope-a",
      engine: "codex",
      nativeId: "pending",
      configDir: "/cfg/codex",
      createdAt: 100,
    });
    expect(store.provenanceByLaunchId("launch-1")).toMatchObject({
      launchId: "launch-1",
      scopeKey: "scope-a",
      originSource: "launched",
      address: null,
      endedAt: null,
    });
    store.completeLaunchIntent({
      launchId: "launch-1",
      address: "t-10",
      pid: 555,
      processCreateTime: "133800000000000000",
    });
    store.upsertTerminal({
      address: "t-10",
      engine: "codex",
      nativeId: "pending",
      cwd: "/work",
      launchId: "launch-1",
      scopeKey: "scope-a",
      originSource: "launched",
      pid: 555,
      processCreateTime: "133800000000000000",
      configDir: "/cfg/codex",
    });
    // Subsequent scan upsert must never downgrade a launched row
    store.upsertScannedTerminal({ address: "t-10", engine: "codex", nativeId: "pending", cwd: "/work" });
    expect(store.terminal("t-10")).toMatchObject({ originSource: "launched", launchId: "launch-1", scopeKey: "scope-a" });

    // A scanned-only terminal has no provenance and stays scanned even if a later upsertTerminal collides on address (P1.02)
    store.upsertScannedTerminal({ address: "t-scan", engine: "claude", nativeId: "ext-1", cwd: "/work" });
    expect(store.terminal("t-scan")).toMatchObject({ originSource: "scanned", launchId: null, scopeKey: null });
    expect(store.provenanceByAddress("t-scan", "scope-a")).toBeNull();
    store.upsertTerminal({ address: "t-scan", engine: "claude", nativeId: "ext-1", cwd: "/work", originSource: "launched", launchId: "forged", scopeKey: "scope-a" });
    expect(store.terminal("t-scan")).toMatchObject({ originSource: "scanned", launchId: null, scopeKey: null });

    // Provisional ref lookup & cross-scope isolation on shared address (P1.02 / P1.05)
    store.setProvisionalRef("launch-1", "codex:pending-a1b2c3d4");
    expect(store.provenanceByProvisionalRef("codex:pending-a1b2c3d4", "scope-a")?.launchId).toBe("launch-1");
    expect(store.provenanceByProvisionalRef("codex:pending-a1b2c3d4", "scope-b")).toBeNull();

    // Same-address collision from scope-b MUST NOT overwrite scope-a's open row metadata in `terminals` (P1.02)
    store.recordLaunchIntent({
      launchId: "launch-b-1",
      scopeKey: "scope-b",
      engine: "claude",
      nativeId: "b-native",
      accountId: "acc-b",
      cwd: "/work-b",
      createdAt: 200,
    });
    store.completeLaunchIntent({ launchId: "launch-b-1", address: "t-10", pid: 666, processCreateTime: "133800000000000999" });
    store.upsertTerminal({
      address: "t-10",
      engine: "claude",
      nativeId: "b-native",
      cwd: "/work-b",
      accountId: "acc-b",
      launchId: "launch-b-1",
      scopeKey: "scope-b",
      originSource: "launched",
    });
    expect(store.terminal("t-10")).toMatchObject({ engine: "codex", nativeId: "pending", cwd: "/work", launchId: "launch-1", scopeKey: "scope-a" });
    // Scoped setNativeId/endTerminal for scope-b MUST NOT mutate scope-a's row
    store.setNativeId("t-10", "b-updated", { launchId: "launch-b-1", scopeKey: "scope-b" });
    expect(store.terminal("t-10")?.nativeId).toBe("pending");
    expect(store.provenanceByLaunchId("launch-b-1")?.nativeId).toBe("b-updated");
    store.endTerminal("t-10", 0, { launchId: "launch-b-1", scopeKey: "scope-b" });
    expect(store.openProvenanceForScope("scope-a")).toHaveLength(1);
    expect(store.openProvenanceForScope("scope-b")).toHaveLength(0);

    // Updating nativeId and ending terminal is strictly scoped by launchId / scopeKey
    store.setNativeId("t-10", "019a-real", { launchId: "launch-1", scopeKey: "scope-a" });
    expect(store.provenanceByAddress("t-10", "scope-a")?.nativeId).toBe("019a-real");
    expect(store.openProvenanceForScope("scope-a")).toHaveLength(1);
    store.endTerminal("t-10", 0, { launchId: "launch-1", scopeKey: "scope-a" });
    expect(store.openProvenanceForScope("scope-a")).toHaveLength(0);
  });

  it("migrates Round-1 database missing provisional_ref and generation columns without failing on index creation (R2.02)", () => {
    const legacyFile = path.join(dir, "r1-legacy.db");
    const raw = new DatabaseSync(legacyFile);
    raw.exec(`
      CREATE TABLE launch_provenance (
        launch_id TEXT PRIMARY KEY,
        scope_key TEXT NOT NULL,
        engine TEXT NOT NULL,
        native_id TEXT NOT NULL,
        config_dir TEXT NOT NULL DEFAULT '',
        origin_source TEXT NOT NULL CHECK (origin_source IN ('launched','scanned')),
        address TEXT,
        pid INTEGER,
        process_create_time TEXT,
        created_at INTEGER NOT NULL,
        ended_at INTEGER
      ) STRICT;
      INSERT INTO launch_provenance(launch_id, scope_key, engine, native_id, config_dir, origin_source, address, pid, process_create_time, created_at, ended_at)
        VALUES ('r1-launch', 'scope-r1', 'claude', 'nat-1', '/cfg', 'launched', 't-r1', 1234, 'Sun Nov 15 09:00:00 2026', 100, NULL);
      CREATE TABLE hc_endpoints (
        socket TEXT PRIMARY KEY,
        scope_key TEXT NOT NULL,
        session TEXT NOT NULL,
        registered_at INTEGER NOT NULL,
        retired_at INTEGER
      ) STRICT;
      INSERT INTO hc_endpoints(socket, scope_key, session, registered_at, retired_at)
        VALUES ('/tmp/r1.sock', 'scope-r1', 'nexbot-0123456789abcdef', 100, NULL);
    `);
    raw.close();

    const migrated = open(legacyFile);
    expect(migrated.provenanceByLaunchId("r1-launch")).toMatchObject({
      launchId: "r1-launch",
      scopeKey: "scope-r1",
      address: "t-r1",
      provisionalRef: null,
    });
    migrated.setProvisionalRef("r1-launch", "codex:pending-11223344");
    expect(migrated.provenanceByProvisionalRef("codex:pending-11223344", "scope-r1")?.launchId).toBe("r1-launch");
    expect(migrated.registeredHcEndpoints("scope-r1")).toMatchObject([{ socket: "/tmp/r1.sock", generation: 1 }]);
  });

  it("registers and retires scoped herdr-core endpoints by scopeKey and generation (P1.04 / P2.02)", () => {
    const store = open();
    const gen1 = store.registerHcEndpoint("\\\\.\\pipe\\nexbot-hc-0123456789abcdef", "scope-a", "nexbot-0123456789abcdef");
    store.registerHcEndpoint("\\\\.\\pipe\\nexbot-hc-fedcba9876543210", "scope-b", "nexbot-fedcba9876543210");
    expect(store.registeredHcEndpoints("scope-a").map((r) => r.session)).toEqual(["nexbot-0123456789abcdef"]);
    expect(store.registeredHcEndpoints("scope-b").map((r) => r.session)).toEqual(["nexbot-fedcba9876543210"]);
    // Re-register increments generation so stale retirement does not drop active endpoint
    const gen2 = store.registerHcEndpoint("\\\\.\\pipe\\nexbot-hc-0123456789abcdef", "scope-a", "nexbot-0123456789abcdef");
    expect(gen2).toBe(gen1 + 1);
    store.retireHcEndpoint("\\\\.\\pipe\\nexbot-hc-0123456789abcdef", gen1);
    expect(store.registeredHcEndpoints("scope-a")).toHaveLength(1);
    store.retireHcEndpoint("\\\\.\\pipe\\nexbot-hc-0123456789abcdef", gen2);
    expect(store.registeredHcEndpoints("scope-a")).toHaveLength(0);
  });

  it("never closes launch_provenance rows when endTerminal omits launchId, and guards endpoint lock release by token (R7.02 / R7.04)", () => {
    const store = open();
    store.recordLaunchIntent({
      launchId: "launch-open-1",
      scopeKey: "scope-a",
      engine: "claude",
      nativeId: "nat-1",
      createdAt: 100,
    });
    store.completeLaunchIntent({ launchId: "launch-open-1", address: "t-same", pid: 4001, processCreateTime: "ct-1" });
    store.recordLaunchIntent({
      launchId: "launch-open-2",
      scopeKey: "scope-a",
      engine: "claude",
      nativeId: "nat-2",
      createdAt: 200,
    });
    store.completeLaunchIntent({ launchId: "launch-open-2", address: "t-same", pid: 4002, processCreateTime: "ct-2" });

    // Calling endTerminal without launchId (with or without scopeKey) MUST leave BOTH launch_provenance rows open!
    store.endTerminal("t-same", 0);
    store.endTerminal("t-same", 0, { scopeKey: "scope-a" });
    expect(store.provenanceByLaunchId("launch-open-1")?.endedAt).toBeNull();
    expect(store.provenanceByLaunchId("launch-open-2")?.endedAt).toBeNull();

    // Closing with an explicit launchId closes ONLY that launchId
    store.endTerminal("t-same", 0, { launchId: "launch-open-2", scopeKey: "scope-a" });
    expect(store.provenanceByLaunchId("launch-open-1")?.endedAt).toBeNull();
    expect(store.provenanceByLaunchId("launch-open-2")?.endedAt).not.toBeNull();

    // Endpoint lock: old token cannot release a newer lock; dead PID takeover succeeds atomically
    expect(store.tryAcquireEndpointLock("/tmp/s1.sock", 5001, "tok-old", () => true)).toBe(true);
    expect(store.tryAcquireEndpointLock("/tmp/s1.sock", 5002, "tok-new", () => true)).toBe(false);
    expect(store.tryAcquireEndpointLock("/tmp/s1.sock", 5002, "tok-new", () => false)).toBe(true);
    // Releasing with old token MUST NOT remove the new holder's lock
    expect(store.releaseEndpointLock("/tmp/s1.sock", 5001, "tok-old")).toBe(true);
    expect(store.tryAcquireEndpointLock("/tmp/s1.sock", 5003, "tok-third", () => true)).toBe(false);
    // Releasing with the current token succeeds and allows the next holder to acquire
    expect(store.releaseEndpointLock("/tmp/s1.sock", 5002, "tok-new")).toBe(true);
    expect(store.tryAcquireEndpointLock("/tmp/s1.sock", 5003, "tok-third", () => true)).toBe(true);
  });

  it("tolerates malformed api_json in accounts rows instead of throwing", () => {
    const file = path.join(dir, "corrupt-api.db");
    const first = open(file);
    first.upsertAccount({ id: "acc_bad", engine: "claude", name: "Broken" });
    first.close();

    const raw = new DatabaseSync(file);
    raw.prepare("UPDATE accounts SET api_json=? WHERE id=?").run("{not-valid-json", "acc_bad");
    raw.close();

    const second = open(file);
    expect(second.getAccount("acc_bad")?.api).toBeNull();
    expect(second.listAccounts().find((entry) => entry.id === "acc_bad")?.api).toBeNull();
  });
});
