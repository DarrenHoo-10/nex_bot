import { createHmac, randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it, vi } from "vitest";
import { enableCapture, readCapture } from "./capture.ts";
import { deriveWorkspaceKey } from "./control.ts";
import {
  CdcFenceError,
  FREEZE_REQUEST_VERSION,
  FROZEN_RECEIPT_VERSION,
  WORKSPACE_FENCE_FILENAME,
  checkPersistedWorkspaceFence,
  createHandoffFenceController,
  formatAndSignFrozenReceipt,
  formatWorkspaceFenceMarker,
  hasWorkspaceFenceMarker,
  parseFreezeRequestBytes,
  parseWorkspaceFenceMarker,
  validateHandoffDirSecurity,
  validateHandoffFileSecurity,
  verifyAndParseFrozenBytes,
  writeImmutablePrivateFile,
  type CdcFenceErrorCode,
  type CdcFenceFileStat,
  type CdcFenceTarget,
  type HandoffApp,
} from "./fence.ts";
import type { CdcDatabases, CdcSelection } from "./types.ts";

const cleanup: Array<() => void> = [];
afterEach(() => {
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
const SHADOW_WID = "11111111-2222-4333-8444-555555555555";
const OTHER_WID = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const CUT_ID_1 = "22222222-3333-4444-8555-666666666666";
const CUT_ID_2 = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
const ZERO_UUID = "00000000-0000-0000-0000-000000000000";

function makePrivateDir(prefix = "nex-cdc-fence-"): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  if (process.platform !== "win32") chmodSync(dir, 0o700);
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function writePrivateAtomic(filePath: string, data: Buffer | string): void {
  const tmp = `${filePath}.tmp.${randomBytes(4).toString("hex")}`;
  writeFileSync(tmp, data, { mode: 0o600 });
  if (process.platform !== "win32") chmodSync(tmp, 0o600);
  renameSync(tmp, filePath);
}

function signFreezeRequest(
  key: Buffer,
  fields: {
    version?: string;
    workspaceKey: string;
    generation?: string;
    shadowWid?: string;
    cutId?: string;
    cutEpoch?: number | string;
  },
): Buffer {
  const line1 = `${[
    fields.version ?? FREEZE_REQUEST_VERSION,
    fields.workspaceKey,
    fields.generation ?? GEN_A,
    fields.shadowWid ?? SHADOW_WID,
    fields.cutId ?? CUT_ID_1,
    String(fields.cutEpoch ?? 1),
  ].join(" ")}\n`;
  const mac = createHmac("sha256", key).update(line1, "ascii").digest("hex");
  return Buffer.from(`${line1}${mac}\n`, "ascii");
}

function makeDiskWorkspace(subject: string): {
  workspaceDir: string;
  workspaceKey: string;
  dbs: CdcDatabases;
  closeDbs: () => void;
} {
  const workspaceDir = makePrivateDir("nex-ws-");
  const workspaceKey = deriveWorkspaceKey(ISSUER, subject);
  const core = new DatabaseSync(path.join(workspaceDir, "core.db"));
  const runtime = new DatabaseSync(path.join(workspaceDir, "runtime.db"));
  let closed = false;
  const closeDbs = () => {
    if (closed) return;
    closed = true;
    try {
      runtime.close();
    } catch {
      // ignore
    }
    try {
      core.close();
    } catch {
      // ignore
    }
  };
  cleanup.push(closeDbs);

  core.exec(`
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
    CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL) STRICT;
  `);
  core.prepare("INSERT INTO identity_provider(id,type,base_url,display_name,connected,external_identity_id) VALUES(1,'nex-user',?,'NexorAI',1,'ext-1')")
    .run(ISSUER);
  core.prepare("INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status) VALUES('ext-1','owner','native-v1',?,?,'active')")
    .run(ISSUER, subject);
  runtime.exec("CREATE TABLE proj (id INTEGER PRIMARY KEY, val TEXT NOT NULL) STRICT;");

  return { workspaceDir, workspaceKey, dbs: { core, runtime }, closeDbs };
}

function makeStat(overrides: Partial<CdcFenceFileStat> & { file?: boolean; dir?: boolean; symlink?: boolean } = {}): CdcFenceFileStat {
  return {
    isFile: () => overrides.file ?? true,
    isDirectory: () => overrides.dir ?? false,
    isSymbolicLink: () => overrides.symlink ?? false,
    mode: overrides.mode ?? 0o100600,
    uid: overrides.uid ?? 1000,
    nlink: overrides.nlink ?? 1,
    size: overrides.size ?? 128,
    dev: overrides.dev ?? 1,
    ino: overrides.ino ?? 10,
    mtimeMs: overrides.mtimeMs ?? 1000,
    ctimeMs: overrides.ctimeMs ?? 1000,
  };
}

describe("CDC handoff fence protocol and single-writer durability", () => {
  it("parses and verifies signed freeze requests, frozen receipts, and fence markers strictly", () => {
    const key = randomBytes(32);
    const wsKey = deriveWorkspaceKey(ISSUER, "sub-protocol");
    const expected = { workspaceKey: wsKey, generation: GEN_A, shadowWid: SHADOW_WID };

    const validReq = signFreezeRequest(key, { workspaceKey: wsKey, cutId: CUT_ID_1, cutEpoch: 3 });
    expect(parseFreezeRequestBytes(validReq, key, expected)).toMatchObject({
      version: FREEZE_REQUEST_VERSION,
      workspaceKey: wsKey,
      generation: GEN_A,
      shadowWid: SHADOW_WID,
      cutId: CUT_ID_1,
      cutEpoch: 3,
    });

    // Reject zero UUID cutId, cutEpoch=0, leading zero, CRLF, tampered signature, binding mismatch
    expect(() => parseFreezeRequestBytes(signFreezeRequest(key, { workspaceKey: wsKey, cutId: ZERO_UUID }), key, expected)).toThrow(CdcFenceError);
    expect(() => parseFreezeRequestBytes(signFreezeRequest(key, { workspaceKey: wsKey, cutEpoch: 0 }), key, expected)).toThrow(CdcFenceError);
    expect(() => parseFreezeRequestBytes(signFreezeRequest(key, { workspaceKey: wsKey, cutEpoch: "01" }), key, expected)).toThrow(CdcFenceError);
    expect(() => parseFreezeRequestBytes(signFreezeRequest(key, { workspaceKey: wsKey, shadowWid: OTHER_WID }), key, expected)).toThrow(CdcFenceError);
    expect(() => parseFreezeRequestBytes(signFreezeRequest(key, { workspaceKey: wsKey, generation: GEN_B }), key, expected)).toThrow(CdcFenceError);
    expect(() => parseFreezeRequestBytes(Buffer.from(validReq.toString("ascii").replace(/\n/g, "\r\n"), "ascii"), key, expected)).toThrow(CdcFenceError);

    const tampered = Buffer.from(validReq);
    tampered[tampered.byteLength - 2] = tampered[tampered.byteLength - 2] === 0x30 ? 0x31 : 0x30;
    expect(() => parseFreezeRequestBytes(tampered, key, expected)).toThrow(CdcFenceError);

    const frozenBytes = formatAndSignFrozenReceipt(key, {
      workspaceKey: wsKey,
      generation: GEN_A,
      shadowWid: SHADOW_WID,
      cutId: CUT_ID_1,
      cutEpoch: 3,
      coreSchema: 10,
      coreSeq: 42,
      runtimeSchema: 4,
      runtimeSeq: 7,
    });
    expect(verifyAndParseFrozenBytes(frozenBytes, key)).toMatchObject({
      version: FROZEN_RECEIPT_VERSION,
      workspaceKey: wsKey,
      generation: GEN_A,
      shadowWid: SHADOW_WID,
      cutId: CUT_ID_1,
      cutEpoch: 3,
      coreSchema: 10,
      coreSeq: 42,
      runtimeSchema: 4,
      runtimeSeq: 7,
    });

    const marker = formatWorkspaceFenceMarker({
      workspaceKey: wsKey,
      generation: GEN_A,
      shadowWid: SHADOW_WID,
      cutId: CUT_ID_1,
      cutEpoch: 3,
    });
    expect(parseWorkspaceFenceMarker(marker)).toMatchObject({
      workspaceKey: wsKey,
      generation: GEN_A,
      shadowWid: SHADOW_WID,
      cutId: CUT_ID_1,
      cutEpoch: 3,
    });
  });

  it("enforces POSIX 0700/0600 permissions, single link (nlink=1), and symlink rejection", () => {
    const okDir = makeStat({ file: false, dir: true, mode: 0o040700, uid: 1000, size: 4096 });
    const okFile = makeStat({ file: true, dir: false, mode: 0o100600, uid: 1000, nlink: 1, size: 64 });
    expect(() => validateHandoffDirSecurity(okDir, { platform: "linux", uid: 1000 })).not.toThrow();
    expect(() => validateHandoffFileSecurity(okFile, okDir, 1024, { platform: "linux", uid: 1000 })).not.toThrow();

    expect(() => validateHandoffDirSecurity(makeStat({ file: false, dir: true, symlink: true }), { platform: "linux", uid: 1000 })).toThrow(CdcFenceError);
    expect(() => validateHandoffDirSecurity(makeStat({ file: false, dir: true, mode: 0o040755 }), { platform: "linux", uid: 1000 })).toThrow(CdcFenceError);
    expect(() => validateHandoffFileSecurity(makeStat({ symlink: true }), okDir, 1024, { platform: "linux", uid: 1000 })).toThrow(CdcFenceError);
    expect(() => validateHandoffFileSecurity(makeStat({ mode: 0o100644 }), okDir, 1024, { platform: "linux", uid: 1000 })).toThrow(CdcFenceError);
    expect(() => validateHandoffFileSecurity(makeStat({ nlink: 2 }), okDir, 1024, { platform: "linux", uid: 1000 })).toThrow(CdcFenceError);
    expect(() => validateHandoffFileSecurity(makeStat({ uid: 2000 }), okDir, 1024, { platform: "linux", uid: 1000 })).toThrow(CdcFenceError);
  });

  it("freezes a child workspace only after drain and closed watermark re-verification, keeps CDC active and schema_version intact, and survives config removal", async () => {
    const handoffDir = makePrivateDir("nex-handoff-");
    const ackDir = makePrivateDir("nex-ack-");
    const subject = "sub-child-secret-99";
    const ws = makeDiskWorkspace(subject);
    const selection: CdcSelection = { workspaceKey: ws.workspaceKey, generation: GEN_A, maxEvents: 100 };

    enableCapture(ws.dbs, selection);
    ws.dbs.core.prepare("INSERT INTO notes(id, body) VALUES(1, 'hello')").run();
    ws.dbs.core.prepare("INSERT INTO notes(id, body) VALUES(2, 'world')").run();
    ws.dbs.runtime.prepare("INSERT INTO proj(id, val) VALUES(1, 'p1')").run();
    const expectedWm = readCapture(ws.dbs, selection);

    const handoffKey = randomBytes(32);
    writePrivateAtomic(path.join(handoffDir, `${ws.workspaceKey}.handoff-key`), handoffKey);
    writePrivateAtomic(path.join(ackDir, `${ws.workspaceKey}.binding`), `${GEN_A} ${SHADOW_WID}\n`);

    let inFlight = 1;
    let drainAllowed = false;
    let stopped = false;
    let admissionFrozen = false;
    let committed = false;
    const logs: Array<{ level: string; code: CdcFenceErrorCode }> = [];

    const target: CdcFenceTarget = {
      id: ws.workspaceKey,
      isRoot: false,
      expectedKey: ws.workspaceKey,
      workspaceDir: ws.workspaceDir,
      dbs: ws.dbs,
      app: { handoff: { hasStoppedAdmission: () => stopped } } as HandoffApp,
      isEligible: () => !committed,
      inFlightCount: () => inFlight,
      beginAdmissionFreeze: () => {
        admissionFrozen = true;
      },
      cancelAdmissionFreeze: () => {
        admissionFrozen = false;
      },
      commitFrozen: async () => {
        committed = true;
        ws.closeDbs();
      },
    };

    const drainSpy = vi.fn(async () => drainAllowed);
    const controller = createHandoffFenceController({
      issuer: ISSUER,
      handoffDir,
      ackDir,
      listTargets: () => [target],
      isSubjectDeleted: () => false,
      getAuthorizedCapture: (k) => (k === ws.workspaceKey ? selection : undefined),
      drain: drainSpy,
      log: (level, code) => logs.push({ level, code }),
    });
    cleanup.push(() => controller.close());

    // 1. Env var alone without .request does nothing
    await controller.poll();
    expect(drainSpy).not.toHaveBeenCalled();
    expect(committed).toBe(false);
    expect(checkPersistedWorkspaceFence(ws.workspaceDir, ws.workspaceKey, handoffDir)).toEqual({ fenced: false });

    // 2. Signed request arrives while in-flight HTTP request is active -> busy, no fence, no drain, no .frozen
    writePrivateAtomic(
      path.join(handoffDir, `${ws.workspaceKey}.request`),
      signFreezeRequest(handoffKey, { workspaceKey: ws.workspaceKey, cutId: CUT_ID_1, cutEpoch: 1 }),
    );
    await controller.poll();
    expect(drainSpy).not.toHaveBeenCalled();
    expect(admissionFrozen).toBe(false);
    expect(existsSync(path.join(ws.workspaceDir, WORKSPACE_FENCE_FILENAME))).toBe(false);
    expect(existsSync(path.join(handoffDir, `${ws.workspaceKey}.frozen`))).toBe(false);

    // 3. In-flight hits 0, but drainForHandoff reports busy (false) -> rolls back admission freeze, no .frozen
    inFlight = 0;
    await controller.poll();
    expect(drainSpy).toHaveBeenCalledTimes(1);
    expect(admissionFrozen).toBe(false);
    expect(committed).toBe(false);
    expect(existsSync(path.join(ws.workspaceDir, WORKSPACE_FENCE_FILENAME))).toBe(false);
    expect(existsSync(path.join(handoffDir, `${ws.workspaceKey}.frozen`))).toBe(false);

    stopped = true;
    await controller.poll();
    expect(admissionFrozen).toBe(true);
    expect(committed).toBe(false);
    expect(existsSync(path.join(handoffDir, `${ws.workspaceKey}.frozen`))).toBe(false);

    // 4. Drain succeeds -> persists workspace marker, closes DBs, verifies closed watermarks, writes immutable .frozen
    drainAllowed = true;
    await controller.poll();
    expect(committed).toBe(true);
    expect(existsSync(path.join(ws.workspaceDir, WORKSPACE_FENCE_FILENAME))).toBe(true);
    const frozenPath = path.join(handoffDir, `${ws.workspaceKey}.frozen`);
    expect(existsSync(frozenPath)).toBe(true);

    const parsedFrozen = verifyAndParseFrozenBytes(readFileSync(frozenPath), handoffKey);
    expect(parsedFrozen).toMatchObject({
      workspaceKey: ws.workspaceKey,
      generation: GEN_A,
      shadowWid: SHADOW_WID,
      cutId: CUT_ID_1,
      cutEpoch: 1,
      coreSchema: expectedWm.core.schema_version,
      coreSeq: 2,
      runtimeSchema: expectedWm.runtime.schema_version,
      runtimeSeq: 1,
    });

    // Verify closed DB still has state='active', intact schema_version, and untouched business rows
    const roCore = new DatabaseSync(path.join(ws.workspaceDir, "core.db"), { readOnly: true });
    const roRuntime = new DatabaseSync(path.join(ws.workspaceDir, "runtime.db"), { readOnly: true });
    cleanup.push(() => roCore.close(), () => roRuntime.close());
    const afterWm = readCapture({ core: roCore, runtime: roRuntime }, selection);
    expect(afterWm).toEqual(expectedWm);
    expect((roCore.prepare("SELECT count(*) AS cnt FROM notes").get() as { cnt: number }).cnt).toBe(2);

    // 5. Removing request & handoffDir still keeps persisted workspace fence active on restart!
    unlinkSync(path.join(handoffDir, `${ws.workspaceKey}.request`));
    expect(checkPersistedWorkspaceFence(ws.workspaceDir, ws.workspaceKey, undefined)).toEqual({
      fenced: true,
      reason: "workspace_marker",
    });

    // 6. Removing workspace marker while .frozen remains in handoffDir STILL fences!
    unlinkSync(path.join(ws.workspaceDir, WORKSPACE_FENCE_FILENAME));
    expect(checkPersistedWorkspaceFence(ws.workspaceDir, ws.workspaceKey, handoffDir)).toEqual({
      fenced: true,
      reason: "handoff_frozen",
    });

    // 7. Immutable file refuses overwrite
    expect(() => writeImmutablePrivateFile(frozenPath, Buffer.from("overwrite\n", "ascii"))).toThrow(CdcFenceError);
    expect(logs).toEqual([]);
  });

  it("fails closed on root workspace freeze without touching root or leaking sensitive info", async () => {
    const handoffDir = makePrivateDir("nex-handoff-root-");
    const ackDir = makePrivateDir("nex-ack-root-");
    const rootSub = "sub-root-secret-owner";
    const ws = makeDiskWorkspace(rootSub);
    const selection: CdcSelection = { workspaceKey: ws.workspaceKey, generation: GEN_A, maxEvents: 100 };
    enableCapture(ws.dbs, selection);

    const handoffKey = randomBytes(32);
    writePrivateAtomic(path.join(handoffDir, `${ws.workspaceKey}.handoff-key`), handoffKey);
    writePrivateAtomic(path.join(ackDir, `${ws.workspaceKey}.binding`), `${GEN_A} ${SHADOW_WID}\n`);
    writePrivateAtomic(
      path.join(handoffDir, `${ws.workspaceKey}.request`),
      signFreezeRequest(handoffKey, { workspaceKey: ws.workspaceKey, cutId: CUT_ID_2, cutEpoch: 1 }),
    );

    const beginSpy = vi.fn();
    const drainSpy = vi.fn(async () => true);
    const commitSpy = vi.fn(async () => {});
    const logs: Array<{ level: string; code: CdcFenceErrorCode }> = [];

    const rootTarget: CdcFenceTarget = {
      id: "root",
      isRoot: true,
      workspaceDir: ws.workspaceDir,
      dbs: ws.dbs,
      app: {} as HandoffApp,
      isEligible: () => true,
      inFlightCount: () => 0,
      beginAdmissionFreeze: beginSpy,
      cancelAdmissionFreeze: () => {},
      commitFrozen: commitSpy,
    };

    const controller = createHandoffFenceController({
      issuer: ISSUER,
      handoffDir,
      ackDir,
      listTargets: () => [rootTarget],
      isSubjectDeleted: () => false,
      getAuthorizedCapture: (k) => (k === ws.workspaceKey ? selection : undefined),
      drain: drainSpy,
      log: (level, code) => logs.push({ level, code }),
    });
    cleanup.push(() => controller.close());

    await controller.poll();
    expect(beginSpy).not.toHaveBeenCalled();
    expect(drainSpy).not.toHaveBeenCalled();
    expect(commitSpy).not.toHaveBeenCalled();
    expect(existsSync(path.join(ws.workspaceDir, WORKSPACE_FENCE_FILENAME))).toBe(false);
    expect(existsSync(path.join(handoffDir, `${ws.workspaceKey}.frozen`))).toBe(false);
    expect(logs).toEqual([{ level: "error", code: "fence_root_unsupported" }]);

    const dumped = JSON.stringify(logs);
    expect(dumped).not.toContain(rootSub);
    expect(dumped).not.toContain(ws.workspaceKey);
    expect(dumped).not.toContain(handoffDir);
    expect(dumped).not.toContain(CUT_ID_2);
  });

  it.each(["stray write", "missing database", "withdrawn request", "old receipt"])("refuses a new frozen receipt on %s", async (reason) => {
    const handoffDir = makePrivateDir("nex-handoff-drift-");
    const ackDir = makePrivateDir("nex-ack-drift-");
    const ws = makeDiskWorkspace("sub-drift-user");
    const selection: CdcSelection = { workspaceKey: ws.workspaceKey, generation: GEN_A, maxEvents: 100 };
    enableCapture(ws.dbs, selection);

    const handoffKey = randomBytes(32);
    writePrivateAtomic(path.join(handoffDir, `${ws.workspaceKey}.handoff-key`), handoffKey);
    writePrivateAtomic(path.join(ackDir, `${ws.workspaceKey}.binding`), `${GEN_A} ${SHADOW_WID}\n`);
    writePrivateAtomic(
      path.join(handoffDir, `${ws.workspaceKey}.request`),
      signFreezeRequest(handoffKey, { workspaceKey: ws.workspaceKey, cutId: CUT_ID_1, cutEpoch: 2 }),
    );

    const frozen = path.join(handoffDir, `${ws.workspaceKey}.frozen`);
    if (reason === "old receipt") {
      const marks = readCapture(ws.dbs, selection);
      writePrivateAtomic(frozen, formatAndSignFrozenReceipt(handoffKey, {
        workspaceKey: ws.workspaceKey, generation: GEN_A, shadowWid: SHADOW_WID, cutId: CUT_ID_1, cutEpoch: 2,
        coreSchema: marks.core.schema_version, coreSeq: marks.core.seq,
        runtimeSchema: marks.runtime.schema_version, runtimeSeq: marks.runtime.seq,
      }));
    }
    const logs: Array<{ level: string; code: CdcFenceErrorCode }> = [];
    const target: CdcFenceTarget = {
      id: ws.workspaceKey,
      isRoot: false,
      expectedKey: ws.workspaceKey,
      workspaceDir: ws.workspaceDir,
      dbs: ws.dbs,
      app: {} as HandoffApp,
      isEligible: () => true,
      inFlightCount: () => 0,
      beginAdmissionFreeze: () => {},
      cancelAdmissionFreeze: () => {},
      commitFrozen: async () => {
        if (reason === "stray write") ws.dbs.core.prepare("INSERT INTO notes(id, body) VALUES(99, 'stray')").run();
        ws.closeDbs();
        if (reason === "missing database") unlinkSync(path.join(ws.workspaceDir, "runtime.db"));
        if (reason === "withdrawn request") unlinkSync(path.join(handoffDir, `${ws.workspaceKey}.request`));
      },
    };

    const controller = createHandoffFenceController({
      issuer: ISSUER,
      handoffDir,
      ackDir,
      listTargets: () => [target],
      isSubjectDeleted: () => false,
      getAuthorizedCapture: (k) => (k === ws.workspaceKey ? selection : undefined),
      drain: async () => true,
      log: (level, code) => logs.push({ level, code }),
    });
    cleanup.push(() => controller.close());

    await controller.poll();
    if (reason === "old receipt") {
      expect(existsSync(path.join(ws.workspaceDir, WORKSPACE_FENCE_FILENAME))).toBe(false);
      expect(ws.dbs.core.isOpen).toBe(true);
      expect(logs.some((l) => l.code === "fence_conflict")).toBe(true);
      return;
    }
    expect(existsSync(path.join(ws.workspaceDir, WORKSPACE_FENCE_FILENAME))).toBe(true);
    expect(existsSync(frozen)).toBe(false);
    expect(logs.some((l) => l.level === "error")).toBe(true);
  });

  it("freezes a decoupled legacy root workspace via drainForHandoff(app, false) without touching sibling workspaces", async () => {
    const handoffDir = makePrivateDir("nex-handoff-decoupled-");
    const ackDir = makePrivateDir("nex-ack-decoupled-");
    const legacyRoot = makeDiskWorkspace("sub-decoupled-root");
    const siblingChild = makeDiskWorkspace("sub-sibling-child");
    const rootSelection: CdcSelection = { workspaceKey: legacyRoot.workspaceKey, generation: GEN_A, maxEvents: 100 };
    const siblingSelection: CdcSelection = { workspaceKey: siblingChild.workspaceKey, generation: GEN_B, maxEvents: 100 };

    enableCapture(legacyRoot.dbs, rootSelection);
    enableCapture(siblingChild.dbs, siblingSelection);
    legacyRoot.dbs.core.prepare("INSERT INTO notes(id, body) VALUES(1, 'root-note')").run();
    siblingChild.dbs.core.prepare("INSERT INTO notes(id, body) VALUES(1, 'child-note')").run();

    const handoffKey = randomBytes(32);
    writePrivateAtomic(path.join(handoffDir, `${legacyRoot.workspaceKey}.handoff-key`), handoffKey);
    writePrivateAtomic(path.join(ackDir, `${legacyRoot.workspaceKey}.binding`), `${GEN_A} ${SHADOW_WID}\n`);
    writePrivateAtomic(
      path.join(handoffDir, `${legacyRoot.workspaceKey}.request`),
      signFreezeRequest(handoffKey, { workspaceKey: legacyRoot.workspaceKey, cutId: CUT_ID_2, cutEpoch: 1 }),
    );

    let rootCommitted = false;
    let siblingCommitted = false;
    const drainCalls: boolean[] = [];
    const rootTarget: CdcFenceTarget = {
      id: legacyRoot.workspaceKey,
      isRoot: false,
      expectedKey: legacyRoot.workspaceKey,
      workspaceDir: legacyRoot.workspaceDir,
      dbs: legacyRoot.dbs,
      app: {} as HandoffApp,
      isEligible: () => !rootCommitted,
      inFlightCount: () => 0,
      beginAdmissionFreeze: () => {},
      cancelAdmissionFreeze: () => {},
      commitFrozen: async () => {
        rootCommitted = true;
        legacyRoot.closeDbs();
      },
    };
    const siblingTarget: CdcFenceTarget = {
      id: siblingChild.workspaceKey,
      isRoot: false,
      expectedKey: siblingChild.workspaceKey,
      workspaceDir: siblingChild.workspaceDir,
      dbs: siblingChild.dbs,
      app: {} as HandoffApp,
      isEligible: () => true,
      inFlightCount: () => 0,
      beginAdmissionFreeze: () => {},
      cancelAdmissionFreeze: () => {},
      commitFrozen: async () => {
        siblingCommitted = true;
        siblingChild.closeDbs();
      },
    };

    const controller = createHandoffFenceController({
      issuer: ISSUER,
      handoffDir,
      ackDir,
      listTargets: () => [rootTarget, siblingTarget],
      isSubjectDeleted: () => false,
      getAuthorizedCapture: (k) => (k === legacyRoot.workspaceKey ? rootSelection : k === siblingChild.workspaceKey ? siblingSelection : undefined),
      drain: async (_app, isRoot) => {
        drainCalls.push(isRoot);
        return true;
      },
      log: () => {},
    });
    cleanup.push(() => controller.close());

    await controller.poll();
    expect(drainCalls).toEqual([false]);
    expect(rootCommitted).toBe(true);
    expect(siblingCommitted).toBe(false);
    expect(siblingChild.dbs.core.isOpen).toBe(true);
    expect(hasWorkspaceFenceMarker(legacyRoot.workspaceDir)).toBe(true);
    expect(hasWorkspaceFenceMarker(siblingChild.workspaceDir)).toBe(false);
    expect(existsSync(path.join(handoffDir, `${legacyRoot.workspaceKey}.frozen`))).toBe(true);
  });
});
