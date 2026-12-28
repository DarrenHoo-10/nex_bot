import { createHash, createHmac, randomBytes } from "node:crypto";
import { chmodSync, mkdtempSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CDC_ACK_VERSION } from "./ack.ts";
import type { CdcAckOptions, CdcAckProgress } from "./capture.ts";
import {
  CdcControlError,
  createCdcController,
  deriveWorkspaceKey,
  loadCdcConfigFile,
  parseCdcConfigJson,
  pauseIfInstalled,
  validateConfigFileSecurity,
  verifyWorkspaceIdentity,
  type CdcCaptureAdapter,
  type CdcControlErrorCode,
  type CdcFileStat,
  type CdcWorkspaceEntry,
} from "./control.ts";
import type { CdcDatabases, CdcSelection, CdcWatermark } from "./types.ts";

const cleanup: Array<() => void> = [];
afterEach(() => {
  vi.useRealTimers();
  for (const fn of cleanup.splice(0).reverse()) {
    try {
      fn();
    } catch {
      // ignore teardown errors
    }
  }
});

const ISSUER = "https://user.nexorai.example";
const GEN_A = "a".repeat(32);
const GEN_B = "b".repeat(32);

function makeTempDir(): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-cdc-control-"));
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function writePrivateConfigAtomic(filePath: string, content: string): void {
  const tmpPath = `${filePath}.tmp.${Math.random().toString(16).slice(2)}`;
  writeFileSync(tmpPath, content, { encoding: "utf8", mode: 0o600 });
  if (process.platform !== "win32") chmodSync(tmpPath, 0o600);
  renameSync(tmpPath, filePath);
}

function createIdentityDb(options?: {
  issuer?: string;
  connected?: number;
  subject?: string;
  extraActiveSubject?: string;
  revokedSubject?: string;
  linkedStatus?: string;
}): DatabaseSync {
  const db = new DatabaseSync(":memory:");
  cleanup.push(() => {
    try {
      db.close();
    } catch {
      // already closed
    }
  });
  db.exec(`
    CREATE TABLE identity_provider (
      id INTEGER PRIMARY KEY,
      type TEXT NOT NULL,
      base_url TEXT NOT NULL,
      display_name TEXT NOT NULL,
      connected INTEGER NOT NULL DEFAULT 0,
      external_identity_id TEXT
    ) STRICT;
    CREATE TABLE external_identities (
      id TEXT PRIMARY KEY,
      user_id TEXT NOT NULL,
      protocol TEXT NOT NULL,
      issuer TEXT NOT NULL,
      subject TEXT NOT NULL,
      status TEXT NOT NULL
    ) STRICT;
  `);
  const issuer = options?.issuer ?? ISSUER;
  const connected = options?.connected ?? 1;
  const linkedId = options?.subject ? "ext-active" : null;
  db.prepare("INSERT INTO identity_provider(id,type,base_url,display_name,connected,external_identity_id) VALUES(1,'nex-user',?,'NexorAI',?,?)")
    .run(issuer, connected, linkedId);
  if (options?.subject) {
    db.prepare("INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status) VALUES('ext-active','owner','native-v1',?,?,?)")
      .run(issuer, options.subject, options.linkedStatus ?? "active");
  }
  if (options?.extraActiveSubject) {
    db.prepare("INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status) VALUES('ext-extra','owner','native-v1',?,?,'active')")
      .run(issuer, options.extraActiveSubject);
  }
  if (options?.revokedSubject) {
    db.prepare("INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status) VALUES('ext-revoked','owner','native-v1',?,?,'revoked')")
      .run(issuer, options.revokedSubject);
  }
  return db;
}

function createRuntimeDb(): DatabaseSync {
  const db = new DatabaseSync(":memory:");
  cleanup.push(() => {
    try {
      db.close();
    } catch {
      // already closed
    }
  });
  db.exec("CREATE TABLE projection_entries(runtime_id TEXT NOT NULL, seq INTEGER NOT NULL, entry_id TEXT NOT NULL, json TEXT NOT NULL, PRIMARY KEY(runtime_id, seq)) STRICT;");
  return db;
}

function installMetaTable(db: DatabaseSync, source: "core" | "runtime", selection: CdcSelection, state: "active" | "paused" | "overflow" = "active"): void {
  db.exec(`
    CREATE TABLE IF NOT EXISTS __nex_cdc_meta (
      id INTEGER PRIMARY KEY CHECK(id=1),
      version INTEGER NOT NULL,
      source TEXT NOT NULL,
      workspace_key TEXT NOT NULL,
      generation TEXT NOT NULL,
      schema_version INTEGER NOT NULL,
      head INTEGER NOT NULL,
      floor INTEGER NOT NULL,
      max_events INTEGER NOT NULL,
      state TEXT NOT NULL
    ) STRICT;
  `);
  db.prepare(`
    INSERT INTO __nex_cdc_meta(id,version,source,workspace_key,generation,schema_version,head,floor,max_events,state)
    VALUES(1,1,?,?,?,1,0,0,?,?)
    ON CONFLICT(id) DO UPDATE SET
      workspace_key=excluded.workspace_key,
      generation=excluded.generation,
      max_events=excluded.max_events,
      state=excluded.state
  `).run(source, selection.workspaceKey, selection.generation, selection.maxEvents, state);
}

function makeFakeCapture(options?: {
  withPauseIfInstalled?: boolean;
  failReadForKey?: string;
  mismatchReadForKey?: string;
}) {
  const calls: Array<{ op: string; workspaceKey?: string; generation?: string; core: DatabaseSync }> = [];
  const stateByDb = new WeakMap<DatabaseSync, { selection: CdcSelection; state: "active" | "paused" }>();

  const adapter: CdcCaptureAdapter = {
    enableCapture(dbs: CdcDatabases, selection: CdcSelection) {
      calls.push({ op: "enable", workspaceKey: selection.workspaceKey, generation: selection.generation, core: dbs.core });
      stateByDb.set(dbs.core, { selection, state: "active" });
    },
    pauseCapture(dbs: CdcDatabases, selection: CdcSelection) {
      calls.push({ op: "pause", workspaceKey: selection.workspaceKey, generation: selection.generation, core: dbs.core });
      stateByDb.set(dbs.core, { selection, state: "paused" });
    },
    readCapture(dbs: CdcDatabases, selection: CdcSelection): { core: CdcWatermark; runtime: CdcWatermark } {
      calls.push({ op: "read", workspaceKey: selection.workspaceKey, generation: selection.generation, core: dbs.core });
      if (options?.failReadForKey === selection.workspaceKey) {
        throw new Error("simulated half-installed capture");
      }
      const key = options?.mismatchReadForKey === selection.workspaceKey ? "0".repeat(64) : selection.workspaceKey;
      return {
        core: { source: "core", workspace_key: key, generation: selection.generation, schema_version: 1, seq: 0 },
        runtime: { source: "runtime", workspace_key: key, generation: selection.generation, schema_version: 1, seq: 0 },
      };
    },
    ...(options?.withPauseIfInstalled
      ? {
          pauseIfInstalled(dbs: CdcDatabases) {
            const current = stateByDb.get(dbs.core);
            calls.push({ op: "pauseIfInstalled", workspaceKey: current?.selection.workspaceKey, core: dbs.core });
            if (current) stateByDb.set(dbs.core, { selection: current.selection, state: "paused" });
          },
        }
      : {}),
  };

  return { adapter, calls, stateByDb };
}

function makeStat(overrides: Partial<CdcFileStat> & { file?: boolean; dir?: boolean; symlink?: boolean } = {}): CdcFileStat {
  return {
    isFile: () => overrides.file ?? true,
    isDirectory: () => overrides.dir ?? false,
    isSymbolicLink: () => overrides.symlink ?? false,
    mode: overrides.mode ?? 0o100600,
    uid: overrides.uid ?? 1000,
    size: overrides.size ?? 128,
    dev: overrides.dev ?? 1,
    ino: overrides.ino ?? 10,
    mtimeMs: overrides.mtimeMs ?? 1000,
    ctimeMs: overrides.ctimeMs ?? 1000,
  };
}

describe("CDC control plane", () => {
  it("derives workspaceKey from sha256(UTF8(JSON.stringify([issuer, subject])))", () => {
    const key = deriveWorkspaceKey(ISSUER, "sub-owner-1");
    const expected = createHash("sha256").update(JSON.stringify([ISSUER, "sub-owner-1"]), "utf8").digest("hex");
    expect(key).toBe(expected);
    expect(key).toMatch(/^[0-9a-f]{64}$/);
    expect(() => deriveWorkspaceKey("", "sub")).toThrow(CdcControlError);
    expect(() => deriveWorkspaceKey(ISSUER, "")).toThrow(CdcControlError);
  });

  it("strictly validates JSON config and rejects duplicates, unknown keys, and unsupported modes", () => {
    const k1 = deriveWorkspaceKey(ISSUER, "sub-1");
    const k2 = deriveWorkspaceKey(ISSUER, "sub-2");
    const valid = parseCdcConfigJson(
      JSON.stringify({
        version: 1,
        workspaces: [
          { workspaceKey: k1, generation: GEN_A, maxEvents: 1000, mode: "capture" },
          { workspaceKey: k2, generation: GEN_B, maxEvents: 500, mode: "paused" },
        ],
      }),
    );
    expect(valid.version).toBe(1);
    expect(valid.workspaces.size).toBe(2);
    expect(valid.workspaces.get(k1)?.mode).toBe("capture");
    expect(valid.workspaces.get(k2)?.mode).toBe("paused");

    const invalidCases: Array<[string, CdcControlErrorCode]> = [
      ['{"version":2,"workspaces":[]}', "config_invalid_format"],
      ['{"version":1,"workspaces":[],"extra":true}', "config_invalid_format"],
      ['{"version":1,"workspaces":[],"workspaces":[]}', "config_invalid_format"],
      [`{"version":1,"workspaces":[{"workspaceKey":"${k1}","\\u006dode":"paused","mode":"capture","generation":"${GEN_A}","maxEvents":10}]}`, "config_invalid_format"],
      [JSON.stringify({ version: 1, workspaces: [{ workspaceKey: k1, generation: GEN_A, maxEvents: 10, mode: "capture", email: "a@b.c" }] }), "config_invalid_format"],
      [JSON.stringify({ version: 1, workspaces: [{ workspaceKey: k1, generation: GEN_A, maxEvents: 0, mode: "capture" }] }), "config_invalid_format"],
      [JSON.stringify({ version: 1, workspaces: [{ workspaceKey: k1, generation: GEN_A, maxEvents: 1_000_001, mode: "capture" }] }), "config_invalid_format"],
      [JSON.stringify({ version: 1, workspaces: [{ workspaceKey: k1, generation: GEN_A, maxEvents: 10, mode: "rust" }] }), "config_invalid_format"],
      [JSON.stringify({ version: 1, workspaces: [{ workspaceKey: k1.toUpperCase(), generation: GEN_A, maxEvents: 10, mode: "capture" }] }), "config_invalid_format"],
      [
        JSON.stringify({
          version: 1,
          workspaces: [
            { workspaceKey: k1, generation: GEN_A, maxEvents: 10, mode: "capture" },
            { workspaceKey: k1, generation: GEN_B, maxEvents: 20, mode: "paused" },
          ],
        }),
        "config_duplicate_workspace",
      ],
    ];
    for (const [raw, expectedCode] of invalidCases) {
      let caught: unknown;
      try {
        parseCdcConfigJson(raw);
      } catch (error) {
        caught = error;
      }
      expect(caught).toBeInstanceOf(CdcControlError);
      expect((caught as CdcControlError).code).toBe(expectedCode);
    }
  });

  it("rejects unsafe file permissions, symlinks, non-private dirs, and relative paths", () => {
    const okFile = makeStat({ file: true, dir: false, mode: 0o100600, uid: 1000, size: 256 });
    const okDir = makeStat({ file: false, dir: true, mode: 0o040700, uid: 1000, size: 4096 });
    expect(() => validateConfigFileSecurity(okFile, okDir, { platform: "linux", uid: 1000 })).not.toThrow();

    expect(() => validateConfigFileSecurity(makeStat({ symlink: true }), okDir, { platform: "linux", uid: 1000 })).toThrow(CdcControlError);
    expect(() => validateConfigFileSecurity(okFile, makeStat({ dir: true, file: false, symlink: true }), { platform: "linux", uid: 1000 })).toThrow(CdcControlError);
    expect(() => validateConfigFileSecurity(makeStat({ mode: 0o100644 }), okDir, { platform: "linux", uid: 1000 })).toThrow(CdcControlError);
    expect(() => validateConfigFileSecurity(okFile, makeStat({ file: false, dir: true, mode: 0o040755 }), { platform: "linux", uid: 1000 })).toThrow(CdcControlError);
    expect(() => validateConfigFileSecurity(makeStat({ uid: 2000 }), okDir, { platform: "linux", uid: 1000 })).toThrow(CdcControlError);
    expect(() => validateConfigFileSecurity(makeStat({ size: 2 * 1024 * 1024 }), okDir, { platform: "linux", uid: 1000 })).toThrow(CdcControlError);

    expect(loadCdcConfigFile("relative/cdc.json")).toEqual({ kind: "invalid", code: "invalid_config_path" });
    expect(loadCdcConfigFile("")).toEqual({ kind: "disabled" });
    expect(loadCdcConfigFile(undefined)).toEqual({ kind: "disabled" });

    const dir = makeTempDir();
    expect(loadCdcConfigFile(path.join(dir, "missing.json")).kind).toBe("absent");
  });

  it("verifies real identity for root and account workspaces and rejects mismatch or ambiguity", () => {
    const ownerKey = deriveWorkspaceKey(ISSUER, "sub-owner");
    const rootDb = createIdentityDb({ subject: "sub-owner", revokedSubject: "sub-old-revoked" });
    expect(verifyWorkspaceIdentity(rootDb, ISSUER)).toEqual({ ok: true, workspaceKey: ownerKey, subject: "sub-owner" });

    const acctKey = deriveWorkspaceKey(ISSUER, "sub-acct");
    const acctDb = createIdentityDb({ subject: "sub-acct" });
    expect(verifyWorkspaceIdentity(acctDb, ISSUER, acctKey)).toEqual({ ok: true, workspaceKey: acctKey, subject: "sub-acct" });
    expect(verifyWorkspaceIdentity(acctDb, ISSUER, ownerKey).ok).toBe(false);

    const disconnectedDb = createIdentityDb({ subject: "sub-acct", connected: 0 });
    expect(verifyWorkspaceIdentity(disconnectedDb, ISSUER, acctKey)).toEqual({ ok: false, code: "workspace_identity_invalid", mismatched: false });

    const wrongIssuerDb = createIdentityDb({ issuer: "https://other.invalid", subject: "sub-acct" });
    expect(verifyWorkspaceIdentity(wrongIssuerDb, ISSUER, acctKey).ok).toBe(false);

    const ambiguousDb = createIdentityDb({ subject: "sub-acct", extraActiveSubject: "sub-other" });
    expect(verifyWorkspaceIdentity(ambiguousDb, ISSUER, acctKey).ok).toBe(false);

    const revokedLinkedDb = createIdentityDb({ subject: "sub-acct", linkedStatus: "revoked" });
    expect(verifyWorkspaceIdentity(revokedLinkedDb, ISSUER, acctKey).ok).toBe(false);
  });

  it("pauseIfInstalled returns read-only on untouched DBs and pauses installed DBs", () => {
    const coreClean = createIdentityDb({ subject: "sub-clean" });
    const runtimeClean = createRuntimeDb();
    const fakeNoHook = makeFakeCapture({ withPauseIfInstalled: false });

    pauseIfInstalled({ core: coreClean, runtime: runtimeClean }, fakeNoHook.adapter);
    expect(fakeNoHook.calls).toEqual([]);
    expect(coreClean.prepare("SELECT name FROM sqlite_master WHERE name GLOB '__nex_cdc_*'").all()).toEqual([]);
    expect(runtimeClean.prepare("SELECT name FROM sqlite_master WHERE name GLOB '__nex_cdc_*'").all()).toEqual([]);

    const key = deriveWorkspaceKey(ISSUER, "sub-installed");
    const selection: CdcSelection = { workspaceKey: key, generation: GEN_A, maxEvents: 100 };
    installMetaTable(coreClean, "core", selection, "active");
    installMetaTable(runtimeClean, "runtime", selection, "active");
    pauseIfInstalled({ core: coreClean, runtime: runtimeClean }, fakeNoHook.adapter);
    expect(fakeNoHook.calls).toHaveLength(1);
    expect(fakeNoHook.calls[0]).toMatchObject({ op: "pause", workspaceKey: key, generation: GEN_A });

    const fakeWithHook = makeFakeCapture({ withPauseIfInstalled: true });
    pauseIfInstalled({ core: coreClean, runtime: runtimeClean }, fakeWithHook.adapter);
    expect(fakeWithHook.calls).toHaveLength(1);
    expect(fakeWithHook.calls[0]?.op).toBe("pauseIfInstalled");
  });

  it("reconciles root and account workspaces, supports atomic replacement, and fails closed without leaking user info", () => {
    const dir = makeTempDir();
    const configPath = path.join(dir, "cdc.json");

    const rootSub = "sub-root-secret-name";
    const acctSub = "sub-account-secret-name";
    const deletedSub = "sub-deleted-secret-name";
    const unselectedSub = "sub-unselected-secret-name";

    const rootKey = deriveWorkspaceKey(ISSUER, rootSub);
    const acctKey = deriveWorkspaceKey(ISSUER, acctSub);
    const deletedKey = deriveWorkspaceKey(ISSUER, deletedSub);
    const unselectedKey = deriveWorkspaceKey(ISSUER, unselectedSub);

    const rootEntry: CdcWorkspaceEntry = {
      id: "root",
      isRoot: true,
      dbs: { core: createIdentityDb({ subject: rootSub }), runtime: createRuntimeDb() },
      isEligible: () => true,
    };
    const acctEntry: CdcWorkspaceEntry = {
      id: acctKey,
      isRoot: false,
      expectedKey: acctKey,
      dbs: { core: createIdentityDb({ subject: acctSub }), runtime: createRuntimeDb() },
      isEligible: () => true,
    };
    const deletedEntry: CdcWorkspaceEntry = {
      id: deletedKey,
      isRoot: false,
      expectedKey: deletedKey,
      dbs: { core: createIdentityDb({ subject: deletedSub }), runtime: createRuntimeDb() },
      isEligible: () => true,
    };
    const unselectedEntry: CdcWorkspaceEntry = {
      id: unselectedKey,
      isRoot: false,
      expectedKey: unselectedKey,
      dbs: { core: createIdentityDb({ subject: unselectedSub }), runtime: createRuntimeDb() },
      isEligible: () => true,
    };

    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({
        version: 1,
        workspaces: [
          { workspaceKey: rootKey, generation: GEN_A, maxEvents: 1000, mode: "capture" },
          { workspaceKey: acctKey, generation: GEN_A, maxEvents: 2000, mode: "capture" },
          { workspaceKey: deletedKey, generation: GEN_A, maxEvents: 500, mode: "capture" },
        ],
      }),
    );

    const fake = makeFakeCapture({ withPauseIfInstalled: true });
    const logs: Array<{ level: string; code: CdcControlErrorCode }> = [];
    const controller = createCdcController({
      issuer: ISSUER,
      configPath,
      refreshIntervalMs: 0,
      capture: fake.adapter,
      listWorkspaces: () => [rootEntry, acctEntry, deletedEntry, unselectedEntry],
      isSubjectDeleted: (subject) => subject === deletedSub,
      log: (level, code) => logs.push({ level, code }),
    });
    cleanup.push(() => controller.close());

    controller.start();
    expect(fake.stateByDb.get(rootEntry.dbs.core)).toEqual({
      selection: { workspaceKey: rootKey, generation: GEN_A, maxEvents: 1000 },
      state: "active",
    });
    expect(fake.stateByDb.get(acctEntry.dbs.core)).toEqual({
      selection: { workspaceKey: acctKey, generation: GEN_A, maxEvents: 2000 },
      state: "active",
    });
    expect(fake.stateByDb.get(deletedEntry.dbs.core)).toBeUndefined();
    expect(fake.stateByDb.get(unselectedEntry.dbs.core)).toBeUndefined();
    expect(controller.readWorkspaceCapture(rootEntry)?.core.workspace_key).toBe(rootKey);
    expect(controller.readWorkspaceCapture(deletedEntry)).toBeUndefined();

    // Atomic replacement: pause acct, remove root, keep unselected untouched
    const enableCountBefore = fake.calls.filter((c) => c.op === "enable").length;
    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({
        version: 1,
        workspaces: [{ workspaceKey: acctKey, generation: GEN_A, maxEvents: 2000, mode: "paused" }],
      }),
    );
    expect(controller.refresh({ force: true }).kind).toBe("valid");
    expect(fake.calls.filter((c) => c.op === "enable").length).toBe(enableCountBefore);
    expect(fake.stateByDb.get(rootEntry.dbs.core)?.state).toBe("paused");
    expect(fake.stateByDb.get(acctEntry.dbs.core)?.state).toBe("paused");

    // Atomic replacement with corrupt config: must not throw, must log only sanitized code
    writePrivateConfigAtomic(configPath, "{not-json");
    const corruptResult = controller.refresh({ force: true });
    expect(corruptResult).toMatchObject({ kind: "invalid", code: "config_invalid_format" });
    expect(logs.some((entry) => entry.code === "config_invalid_format")).toBe(true);
    const serializedLogs = JSON.stringify(logs);
    expect(serializedLogs).not.toContain(rootSub);
    expect(serializedLogs).not.toContain(acctSub);
    expect(serializedLogs).not.toContain(rootKey);
    expect(serializedLogs).not.toContain(configPath);

    // Removing config file pauses installed workspaces without error
    unlinkSync(configPath);
    expect(controller.refresh({ force: true }).kind).toBe("absent");
  });

  it("fails safe when readCapture verification fails after enableCapture", () => {
    const dir = makeTempDir();
    const configPath = path.join(dir, "cdc.json");
    const key = deriveWorkspaceKey(ISSUER, "sub-half");
    const entry: CdcWorkspaceEntry = {
      id: key,
      isRoot: false,
      expectedKey: key,
      dbs: { core: createIdentityDb({ subject: "sub-half" }), runtime: createRuntimeDb() },
      isEligible: () => true,
    };
    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: key, generation: GEN_A, maxEvents: 100, mode: "capture" }] }),
    );
    const fake = makeFakeCapture({ withPauseIfInstalled: true, failReadForKey: key });
    const codes: CdcControlErrorCode[] = [];
    const controller = createCdcController({
      issuer: ISSUER,
      configPath,
      refreshIntervalMs: 0,
      capture: fake.adapter,
      listWorkspaces: () => [entry],
      isSubjectDeleted: () => false,
      log: (_level, code) => codes.push(code),
    });
    cleanup.push(() => controller.close());

    controller.start();
    expect(codes).toContain("capture_operation_failed");
    expect(fake.stateByDb.get(entry.dbs.core)?.state).toBe("paused");
  });

  it("rejects duplicate verified subjects across loaded workspaces", () => {
    const dir = makeTempDir();
    const configPath = path.join(dir, "cdc.json");
    const dupSub = "sub-duplicate";
    const dupKey = deriveWorkspaceKey(ISSUER, dupSub);
    const rootEntry: CdcWorkspaceEntry = {
      id: "root",
      isRoot: true,
      dbs: { core: createIdentityDb({ subject: dupSub }), runtime: createRuntimeDb() },
      isEligible: () => true,
    };
    const childEntry: CdcWorkspaceEntry = {
      id: dupKey,
      isRoot: false,
      expectedKey: dupKey,
      dbs: { core: createIdentityDb({ subject: dupSub }), runtime: createRuntimeDb() },
      isEligible: () => true,
    };
    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: dupKey, generation: GEN_A, maxEvents: 100, mode: "capture" }] }),
    );
    const fake = makeFakeCapture({ withPauseIfInstalled: true });
    const codes: CdcControlErrorCode[] = [];
    const entries = [rootEntry, childEntry];
    const controller = createCdcController({
      issuer: ISSUER,
      configPath,
      refreshIntervalMs: 0,
      capture: fake.adapter,
      listWorkspaces: () => entries,
      isSubjectDeleted: () => false,
      log: (_level, code) => codes.push(code),
    });
    cleanup.push(() => controller.close());

    controller.start();
    expect(codes).toContain("config_duplicate_workspace");
    expect(fake.calls.filter((c) => c.op === "enable")).toEqual([]);
    entries.pop();
    controller.reconcileWorkspace(rootEntry);
    expect(fake.stateByDb.get(rootEntry.dbs.core)?.state).toBe("active");
    entries.push(childEntry);
    controller.reconcileWorkspace(childEntry);
    expect(fake.stateByDb.get(rootEntry.dbs.core)?.state).toBe("paused");
  });

  it("stops refresh timer before database close and never touches closed databases", () => {
    vi.useFakeTimers();
    const dir = makeTempDir();
    const configPath = path.join(dir, "cdc.json");
    const key = deriveWorkspaceKey(ISSUER, "sub-timer");
    const core = createIdentityDb({ subject: "sub-timer" });
    const runtime = createRuntimeDb();
    const entry: CdcWorkspaceEntry = {
      id: key,
      isRoot: false,
      expectedKey: key,
      dbs: { core, runtime },
      isEligible: () => true,
    };
    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: key, generation: GEN_A, maxEvents: 100, mode: "capture" }] }),
    );
    const fake = makeFakeCapture({ withPauseIfInstalled: true });
    const controller = createCdcController({
      issuer: ISSUER,
      configPath,
      refreshIntervalMs: 500,
      capture: fake.adapter,
      listWorkspaces: () => [entry],
      isSubjectDeleted: () => false,
      log: () => {},
    });

    controller.start();
    expect(fake.stateByDb.get(core)?.state).toBe("active");

    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: key, generation: GEN_A, maxEvents: 100, mode: "paused" }] }),
    );
    vi.advanceTimersByTime(500);
    expect(fake.stateByDb.get(core)?.state).toBe("paused");

    const callsBeforeClose = fake.calls.length;
    controller.close();
    core.close();
    runtime.close();

    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: key, generation: GEN_B, maxEvents: 200, mode: "capture" }] }),
    );
    vi.advanceTimersByTime(5_000);
    controller.refresh({ force: true });
    controller.reconcileWorkspace(entry);
    controller.pauseWorkspace({ core, runtime });
    expect(fake.calls.length).toBe(callsBeforeClose);
  });

  it("stays disabled by default with zero polling when config path is unset", () => {
    vi.useFakeTimers();
    const key = deriveWorkspaceKey(ISSUER, "sub-default-off");
    const core = createIdentityDb({ subject: "sub-default-off" });
    const runtime = createRuntimeDb();
    const entry: CdcWorkspaceEntry = {
      id: key,
      isRoot: false,
      expectedKey: key,
      dbs: { core, runtime },
      isEligible: () => true,
    };
    const fake = makeFakeCapture({ withPauseIfInstalled: false });
    const controller = createCdcController({
      issuer: ISSUER,
      configPath: "",
      refreshIntervalMs: 100,
      capture: fake.adapter,
      listWorkspaces: () => [entry],
      isSubjectDeleted: () => false,
      log: () => {},
    });
    cleanup.push(() => controller.close());

    expect(controller.enabled).toBe(false);
    controller.start();
    vi.advanceTimersByTime(1000);
    expect(fake.calls).toEqual([]);
    expect(core.prepare("SELECT name FROM sqlite_master WHERE name GLOB '__nex_cdc_*'").all()).toEqual([]);
  });

  it("consumes new private ack receipts on refresh even when config is unchanged, bounds work per tick, and skips unchanged done receipts", () => {
    vi.useFakeTimers();
    const configDir = makeTempDir();
    const ackDir = makeTempDir();
    const configPath = path.join(configDir, "cdc.json");
    const sub = "sub-ack-live";
    const key = deriveWorkspaceKey(ISSUER, sub);
    const targetWid = "11111111-2222-4333-8444-555555555555";
    const hmacKey = randomBytes(32);

    const writeAck = (coreSeq: number, runtimeSeq: number, wid = targetWid, gen = GEN_A) => {
      const line1 = `${CDC_ACK_VERSION} ${key} ${gen} ${wid} ${"2".repeat(64)} ${"3".repeat(64)} ${"4".repeat(64)} 1 ${coreSeq} 1 ${runtimeSeq}\n`;
      const mac = createHmac("sha256", hmacKey).update(line1, "ascii").digest("hex");
      const tmp = path.join(ackDir, `${key}.ack.tmp.${randomBytes(4).toString("hex")}`);
      writeFileSync(tmp, `${line1}${mac}\n`, { encoding: "ascii", mode: 0o600 });
      if (process.platform !== "win32") chmodSync(tmp, 0o600);
      renameSync(tmp, path.join(ackDir, `${key}.ack`));
    };

    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: key, generation: GEN_A, maxEvents: 100, mode: "capture" }] }),
    );
    writeFileSync(path.join(ackDir, `${key}.key`), hmacKey, { mode: 0o600 });
    if (process.platform !== "win32") chmodSync(path.join(ackDir, `${key}.key`), 0o600);
    writePrivateConfigAtomic(path.join(ackDir, `${key}.binding`), `${GEN_A} ${targetWid}\n`);

    const core = createIdentityDb({ subject: sub });
    const runtime = createRuntimeDb();
    const entry: CdcWorkspaceEntry = {
      id: key,
      isRoot: false,
      expectedKey: key,
      dbs: { core, runtime },
      isEligible: () => true,
    };

    const ackCalls: Array<{ coreSeq: number; runtimeSeq: number; maxEventsPerDb?: number }> = [];
    let coreFloor = 0;
    let runtimeFloor = 0;
    const baseFake = makeFakeCapture({ withPauseIfInstalled: true });
    const adapter: CdcCaptureAdapter = {
      ...baseFake.adapter,
      acknowledgeCapturePair(
        _dbs: CdcDatabases,
        watermarks: { core: CdcWatermark; runtime: CdcWatermark },
        opts?: CdcAckOptions,
      ): CdcAckProgress {
        ackCalls.push({
          coreSeq: watermarks.core.seq,
          runtimeSeq: watermarks.runtime.seq,
          maxEventsPerDb: opts?.maxEventsPerDb,
        });
        const step = opts?.maxEventsPerDb ?? 500;
        const coreDel = Math.min(watermarks.core.seq - coreFloor, step);
        const rtDel = Math.min(watermarks.runtime.seq - runtimeFloor, step);
        coreFloor += coreDel;
        runtimeFloor += rtDel;
        const coreDone = coreFloor === watermarks.core.seq;
        const rtDone = runtimeFloor === watermarks.runtime.seq;
        return {
          core: { floor: coreFloor, head: watermarks.core.seq, targetSeq: watermarks.core.seq, deleted: coreDel, done: coreDone },
          runtime: { floor: runtimeFloor, head: watermarks.runtime.seq, targetSeq: watermarks.runtime.seq, deleted: rtDel, done: rtDone },
          done: coreDone && rtDone,
        };
      },
    };

    const logs: Array<{ level: string; code: CdcControlErrorCode }> = [];
    const controller = createCdcController({
      issuer: ISSUER,
      configPath,
      ackDir,
      ackBatchSize: 5,
      refreshIntervalMs: 250,
      capture: adapter,
      listWorkspaces: () => [entry],
      isSubjectDeleted: () => false,
      log: (level, code) => logs.push({ level, code }),
    });
    cleanup.push(() => controller.close());

    controller.start();
    expect(ackCalls).toEqual([]);

    // Config stays unchanged, new receipt arrives requiring 2 bounded ticks (8 events with batchSize=5)
    writeAck(8, 6);
    vi.advanceTimersByTime(250);
    expect(ackCalls).toHaveLength(1);
    expect(ackCalls[0]).toEqual({ coreSeq: 8, runtimeSeq: 6, maxEventsPerDb: 5 });
    expect(coreFloor).toBe(5);
    expect(runtimeFloor).toBe(5);

    vi.advanceTimersByTime(250);
    expect(ackCalls).toHaveLength(2);
    expect(coreFloor).toBe(8);
    expect(runtimeFloor).toBe(6);

    // Subsequent ticks with unchanged completed receipt perform zero repeated ack checks
    vi.advanceTimersByTime(1000);
    expect(ackCalls).toHaveLength(2);

    // Atomic replacement with a newer receipt is immediately picked up without config change
    writeAck(10, 7);
    vi.advanceTimersByTime(250);
    expect(ackCalls).toHaveLength(3);
    expect(coreFloor).toBe(10);
    expect(runtimeFloor).toBe(7);

    // Stopping controller before closing DBs prevents any further ack calls
    controller.close();
    core.close();
    runtime.close();
    writeAck(12, 8);
    vi.advanceTimersByTime(1000);
    expect(ackCalls).toHaveLength(3);
    expect(logs).toEqual([]);
  });

  it("refuses ack when config is unset, mode is paused, subject is deleted, or identity is duplicated, without leaking secrets", () => {
    const configDir = makeTempDir();
    const ackDir = makeTempDir();
    const configPath = path.join(configDir, "cdc.json");
    const sub = "sub-secret-user-xyz";
    const key = deriveWorkspaceKey(ISSUER, sub);
    const targetWid = "11111111-2222-4333-8444-555555555555";
    const hmacKey = randomBytes(32);

    writeFileSync(path.join(ackDir, `${key}.key`), hmacKey, { mode: 0o600 });
    if (process.platform !== "win32") chmodSync(path.join(ackDir, `${key}.key`), 0o600);
    writePrivateConfigAtomic(path.join(ackDir, `${key}.binding`), `${GEN_A} ${targetWid}\n`);
    const line1 = `${CDC_ACK_VERSION} ${key} ${GEN_A} ${targetWid} ${"2".repeat(64)} ${"3".repeat(64)} ${"4".repeat(64)} 1 5 1 5\n`;
    const mac = createHmac("sha256", hmacKey).update(line1, "ascii").digest("hex");
    writePrivateConfigAtomic(path.join(ackDir, `${key}.ack`), `${line1}${mac}\n`);

    const core = createIdentityDb({ subject: sub });
    const runtime = createRuntimeDb();
    const entry: CdcWorkspaceEntry = {
      id: key,
      isRoot: false,
      expectedKey: key,
      dbs: { core, runtime },
      isEligible: () => true,
    };

    const ackSpy = vi.fn();
    const baseFake = makeFakeCapture({ withPauseIfInstalled: true });
    const adapter: CdcCaptureAdapter = {
      ...baseFake.adapter,
      acknowledgeCapturePair: ackSpy,
    };

    // 1. Ack dir set without configPath -> disabled, never consumes ack
    const offController = createCdcController({
      issuer: ISSUER,
      configPath: "",
      ackDir,
      refreshIntervalMs: 0,
      capture: adapter,
      listWorkspaces: () => [entry],
      isSubjectDeleted: () => false,
      log: () => {},
    });
    cleanup.push(() => offController.close());
    offController.start();
    expect(ackSpy).not.toHaveBeenCalled();

    // 2. mode = paused -> never consumes ack
    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: key, generation: GEN_A, maxEvents: 100, mode: "paused" }] }),
    );
    let deleted = false;
    const logs: Array<{ level: string; code: CdcControlErrorCode }> = [];
    const controller = createCdcController({
      issuer: ISSUER,
      configPath,
      ackDir,
      refreshIntervalMs: 0,
      capture: adapter,
      listWorkspaces: () => [entry],
      isSubjectDeleted: () => deleted,
      log: (level, code) => logs.push({ level, code }),
    });
    cleanup.push(() => controller.close());
    controller.start();
    expect(ackSpy).not.toHaveBeenCalled();

    // 3. mode = capture, then subject becomes deleted before next ack -> refused & paused
    writePrivateConfigAtomic(
      configPath,
      JSON.stringify({ version: 1, workspaces: [{ workspaceKey: key, generation: GEN_A, maxEvents: 100, mode: "capture" }] }),
    );
    deleted = true;
    controller.refresh({ force: true });
    expect(ackSpy).not.toHaveBeenCalled();

    // 4. Re-enabled with invalid signature -> logged only with sanitized code
    deleted = false;
    writePrivateConfigAtomic(path.join(ackDir, `${key}.ack`), `${line1}${"0".repeat(64)}\n`);
    controller.refresh({ force: true });
    expect(ackSpy).not.toHaveBeenCalled();
    expect(logs.some((l) => l.code === "ack_invalid_signature")).toBe(true);
    const dumped = JSON.stringify(logs);
    expect(dumped).not.toContain(sub);
    expect(dumped).not.toContain(key);
    expect(dumped).not.toContain(ackDir);
    expect(dumped).not.toContain(targetWid);
  });
});
