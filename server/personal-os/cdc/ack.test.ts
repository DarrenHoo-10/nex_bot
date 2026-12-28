import { createHmac, randomBytes } from "node:crypto";
import { chmodSync, mkdtempSync, renameSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import {
  CDC_ACK_VERSION,
  CdcAckError,
  consumeWorkspaceAck,
  parseAckBindingBytes,
  probeWorkspaceAckFingerprint,
  validateAckDirSecurity,
  validateAckFileSecurity,
  verifyAndParseAckBytes,
  type CdcAckFileStat,
} from "./ack.ts";
import { acknowledgeCapturePair, enableCapture, pauseCapture } from "./capture.ts";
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

const WORKSPACE_KEY = "1".repeat(64);
const GEN_A = "a".repeat(32);
const GEN_B = "b".repeat(32);
const TARGET_WID = "111111af-2222-4333-8444-555555555555";
const OTHER_WID = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const BATCH_ID = "2".repeat(64);
const PAYLOAD_DIGEST = "3".repeat(64);
const COMMIT_RECEIPT = "4".repeat(64);

function makePrivateDir(): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-cdc-ack-"));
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

function buildSignedAck(
  key: Buffer,
  fields: {
    version?: string;
    workspaceKey?: string;
    generation?: string;
    targetWid?: string;
    batchId?: string;
    payloadDigest?: string;
    targetCommitReceipt?: string;
    coreSchema: number | string;
    coreSeq: number | string;
    runtimeSchema: number | string;
    runtimeSeq: number | string;
  },
): Buffer {
  const line1 = `${[
    fields.version ?? CDC_ACK_VERSION,
    fields.workspaceKey ?? WORKSPACE_KEY,
    fields.generation ?? GEN_A,
    fields.targetWid ?? TARGET_WID,
    fields.batchId ?? BATCH_ID,
    fields.payloadDigest ?? PAYLOAD_DIGEST,
    fields.targetCommitReceipt ?? COMMIT_RECEIPT,
    String(fields.coreSchema),
    String(fields.coreSeq),
    String(fields.runtimeSchema),
    String(fields.runtimeSeq),
  ].join(" ")}\n`;
  const mac = createHmac("sha256", key).update(line1, "ascii").digest("hex");
  return Buffer.from(`${line1}${mac}\n`, "ascii");
}

function createPairDbs(): CdcDatabases {
  const core = new DatabaseSync(":memory:");
  const runtime = new DatabaseSync(":memory:");
  cleanup.push(
    () => {
      try {
        core.close();
      } catch {
        // already closed
      }
    },
    () => {
      try {
        runtime.close();
      } catch {
        // already closed
      }
    },
  );
  core.exec("CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT NOT NULL) STRICT;");
  runtime.exec("CREATE TABLE proj (id INTEGER PRIMARY KEY, val TEXT NOT NULL) STRICT;");
  return { core, runtime };
}

function readMeta(db: DatabaseSync): { floor: number; head: number; schema_version: number; state: string } {
  return db
    .prepare("SELECT floor, head, schema_version, state FROM __nex_cdc_meta WHERE id = 1")
    .get() as { floor: number; head: number; schema_version: number; state: string };
}

function countEvents(db: DatabaseSync): number {
  const row = db.prepare("SELECT count(*) AS cnt FROM __nex_cdc_events").get() as { cnt: number };
  return row.cnt;
}

function makeStat(overrides: Partial<CdcAckFileStat> & { file?: boolean; dir?: boolean; symlink?: boolean } = {}): CdcAckFileStat {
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

describe("CDC private ack verification and bounded pruning", () => {
  it("parses strict .binding and verifies constant-time HMAC .ack files", () => {
    const key = randomBytes(32);
    const binding = parseAckBindingBytes(Buffer.from(`${GEN_A} ${TARGET_WID}\n`, "ascii"));
    expect(binding).toEqual({ generation: GEN_A, targetWid: TARGET_WID });

    const signed = buildSignedAck(key, {
      coreSchema: 7,
      coreSeq: 12,
      runtimeSchema: 5,
      runtimeSeq: 0,
    });
    const receipt = verifyAndParseAckBytes(signed, key, {
      workspaceKey: WORKSPACE_KEY,
      generation: GEN_A,
      targetWid: TARGET_WID,
    });
    expect(receipt).toMatchObject({
      version: CDC_ACK_VERSION,
      workspaceKey: WORKSPACE_KEY,
      generation: GEN_A,
      targetWid: TARGET_WID,
      batchId: BATCH_ID,
      payloadDigest: PAYLOAD_DIGEST,
      targetCommitReceipt: COMMIT_RECEIPT,
      coreSchema: 7,
      coreSeq: 12,
      runtimeSchema: 5,
      runtimeSeq: 0,
    });
  });

  it("rejects malformed bindings, tampered signatures, extra fields, leading zeros, CRLF, and binding mismatches", () => {
    const key = randomBytes(32);
    expect(() => parseAckBindingBytes(Buffer.from(`${GEN_A} ${TARGET_WID}\r\n`, "ascii"))).toThrow(CdcAckError);
    expect(() => parseAckBindingBytes(Buffer.from(`${GEN_A} ${TARGET_WID.toUpperCase()}\n`, "ascii"))).toThrow(CdcAckError);
    expect(() => parseAckBindingBytes(Buffer.from(`${GEN_A} ${TARGET_WID} extra\n`, "ascii"))).toThrow(CdcAckError);
    expect(() => parseAckBindingBytes(Buffer.from(`${GEN_A} ${TARGET_WID}`, "ascii"))).toThrow(CdcAckError);

    const expected = { workspaceKey: WORKSPACE_KEY, generation: GEN_A, targetWid: TARGET_WID };
    const good = buildSignedAck(key, { coreSchema: 1, coreSeq: 2, runtimeSchema: 1, runtimeSeq: 2 });

    // Wrong key length
    expect(() => verifyAndParseAckBytes(good, randomBytes(31), expected)).toThrow(CdcAckError);
    // Tampered HMAC
    const tampered = Buffer.from(good);
    tampered[tampered.byteLength - 2] = tampered[tampered.byteLength - 2] === 0x30 ? 0x31 : 0x30;
    try {
      verifyAndParseAckBytes(tampered, key, expected);
      expect.unreachable("expected signature rejection");
    } catch (error) {
      expect(error).toBeInstanceOf(CdcAckError);
      expect((error as CdcAckError).code).toBe("ack_invalid_signature");
      expect((error as Error).message).not.toContain(WORKSPACE_KEY);
      expect((error as Error).message).not.toContain(TARGET_WID);
    }

    // CRLF rejected
    const crlf = Buffer.from(good.toString("ascii").replace(/\n/g, "\r\n"), "ascii");
    expect(() => verifyAndParseAckBytes(crlf, key, expected)).toThrow(CdcAckError);

    // Extra token / trailing line rejected even if signed with valid key
    const extraLine1 = `${CDC_ACK_VERSION} ${WORKSPACE_KEY} ${GEN_A} ${TARGET_WID} ${BATCH_ID} ${PAYLOAD_DIGEST} ${COMMIT_RECEIPT} 1 2 1 2 extra\n`;
    const extraSigned = Buffer.from(`${extraLine1}${createHmac("sha256", key).update(extraLine1).digest("hex")}\n`, "ascii");
    expect(() => verifyAndParseAckBytes(extraSigned, key, expected)).toThrow(CdcAckError);

    // Leading zero integer rejected even if signed
    const leadingZero = buildSignedAck(key, { coreSchema: "01", coreSeq: 2, runtimeSchema: 1, runtimeSeq: 2 });
    expect(() => verifyAndParseAckBytes(leadingZero, key, expected)).toThrow(CdcAckError);

    // Unknown generation or mismatched targetWid rejected
    const wrongGen = buildSignedAck(key, { generation: GEN_B, coreSchema: 1, coreSeq: 2, runtimeSchema: 1, runtimeSeq: 2 });
    expect(() => verifyAndParseAckBytes(wrongGen, key, expected)).toThrow(CdcAckError);
    const wrongWid = buildSignedAck(key, { targetWid: OTHER_WID, coreSchema: 1, coreSeq: 2, runtimeSchema: 1, runtimeSeq: 2 });
    expect(() => verifyAndParseAckBytes(wrongWid, key, expected)).toThrow(CdcAckError);
  });

  it("enforces strict POSIX permissions, symlink rejection, and size limits", () => {
    const okDir = makeStat({ file: false, dir: true, mode: 0o040700, uid: 1000, size: 4096 });
    const okFile = makeStat({ file: true, dir: false, mode: 0o100600, uid: 1000, size: 200 });
    expect(() => validateAckDirSecurity(okDir, { platform: "linux", uid: 1000 })).not.toThrow();
    expect(() => validateAckFileSecurity(okFile, okDir, 1024, { platform: "linux", uid: 1000 })).not.toThrow();

    expect(() => validateAckDirSecurity(makeStat({ file: false, dir: true, symlink: true }), { platform: "linux", uid: 1000 })).toThrow(CdcAckError);
    expect(() => validateAckDirSecurity(makeStat({ file: false, dir: true, mode: 0o040755 }), { platform: "linux", uid: 1000 })).toThrow(CdcAckError);
    expect(() => validateAckDirSecurity(makeStat({ file: false, dir: true, uid: 2000 }), { platform: "linux", uid: 1000 })).toThrow(CdcAckError);
    expect(() => validateAckFileSecurity(makeStat({ symlink: true }), okDir, 1024, { platform: "linux", uid: 1000 })).toThrow(CdcAckError);
    expect(() => validateAckFileSecurity(makeStat({ mode: 0o100644 }), okDir, 1024, { platform: "linux", uid: 1000 })).toThrow(CdcAckError);
    expect(() => validateAckFileSecurity(makeStat({ size: 2048 }), okDir, 1024, { platform: "linux", uid: 1000 })).toThrow(CdcAckError);
  });

  it("pre-validates both DBs before pruning, prunes in bounded batches, recovers idempotently after partial crash, and keeps source writes working", () => {
    const dbs = createPairDbs();
    const selection: CdcSelection = { workspaceKey: WORKSPACE_KEY, generation: GEN_A, maxEvents: 15 };
    enableCapture(dbs, selection);

    for (let i = 1; i <= 12; i++) {
      dbs.core.prepare("INSERT INTO items(id, body) VALUES(?, ?)").run(i, `item-${i}`);
    }
    for (let i = 1; i <= 8; i++) {
      dbs.runtime.prepare("INSERT INTO proj(id, val) VALUES(?, ?)").run(i, `proj-${i}`);
    }

    const coreMeta0 = readMeta(dbs.core);
    const runtimeMeta0 = readMeta(dbs.runtime);
    expect(coreMeta0.head).toBe(12);
    expect(runtimeMeta0.head).toBe(8);

    const ackDir = makePrivateDir();
    const key = randomBytes(32);
    writePrivateAtomic(path.join(ackDir, `${WORKSPACE_KEY}.key`), key);
    writePrivateAtomic(path.join(ackDir, `${WORKSPACE_KEY}.binding`), `${GEN_A} ${TARGET_WID}\n`);

    // 1. Pre-check rejects if runtimeSeq > runtime.head WITHOUT modifying core!
    writePrivateAtomic(
      path.join(ackDir, `${WORKSPACE_KEY}.ack`),
      buildSignedAck(key, {
        coreSchema: coreMeta0.schema_version,
        coreSeq: 10,
        runtimeSchema: runtimeMeta0.schema_version,
        runtimeSeq: 99,
      }),
    );
    const badSeq = consumeWorkspaceAck({ ackDir, dbs, selection, batchSize: 5 });
    expect(badSeq).toMatchObject({ kind: "invalid", code: "ack_apply_failed", retryable: false });
    expect(readMeta(dbs.core).floor).toBe(0);
    expect(countEvents(dbs.core)).toBe(12);

    // 2. Valid receipt with bounded batchSize = 5
    const validAck = buildSignedAck(key, {
      coreSchema: coreMeta0.schema_version,
      coreSeq: 12,
      runtimeSchema: runtimeMeta0.schema_version,
      runtimeSeq: 8,
    });
    writePrivateAtomic(path.join(ackDir, `${WORKSPACE_KEY}.ack`), validAck);

    const r1 = consumeWorkspaceAck({ ackDir, dbs, selection, batchSize: 5 });
    expect(r1.kind).toBe("applied");
    if (r1.kind === "applied") {
      expect(r1.progress.core).toMatchObject({ floor: 5, deleted: 5, done: false });
      expect(r1.progress.runtime).toMatchObject({ floor: 5, deleted: 5, done: false });
      expect(r1.progress.done).toBe(false);
    }

    // 3. Simulate cross-DB crash: advance core directly by 5 while runtime stays at 5, then re-consume same receipt
    const partial = acknowledgeCapturePair(
      dbs,
      {
        core: { source: "core", workspace_key: WORKSPACE_KEY, generation: GEN_A, schema_version: coreMeta0.schema_version, seq: 10 },
        runtime: { source: "runtime", workspace_key: WORKSPACE_KEY, generation: GEN_A, schema_version: runtimeMeta0.schema_version, seq: 5 },
      },
      { maxEventsPerDb: 5 },
    );
    expect(partial.core.floor).toBe(10);
    expect(partial.runtime.floor).toBe(5);

    const r2 = consumeWorkspaceAck({ ackDir, dbs, selection, batchSize: 5 });
    expect(r2.kind).toBe("applied");
    if (r2.kind === "applied") {
      expect(r2.progress.core).toMatchObject({ floor: 12, deleted: 2, done: true });
      expect(r2.progress.runtime).toMatchObject({ floor: 8, deleted: 3, done: true });
      expect(r2.progress.done).toBe(true);
    }

    // 4. Re-consuming the same receipt is an idempotent no-op
    const r3 = consumeWorkspaceAck({ ackDir, dbs, selection, batchSize: 5 });
    expect(r3.kind).toBe("applied");
    if (r3.kind === "applied") {
      expect(r3.progress.core.deleted).toBe(0);
      expect(r3.progress.runtime.deleted).toBe(0);
      expect(r3.progress.done).toBe(true);
    }

    // 5. Business data untouched and source writes keep working without hitting maxEvents=15
    const itemCount = (dbs.core.prepare("SELECT count(*) AS cnt FROM items").get() as { cnt: number }).cnt;
    expect(itemCount).toBe(12);
    for (let i = 13; i <= 20; i++) {
      dbs.core.prepare("INSERT INTO items(id, body) VALUES(?, ?)").run(i, `item-${i}`);
    }
    expect(readMeta(dbs.core)).toMatchObject({ floor: 12, head: 20, state: "active" });
    expect(countEvents(dbs.core)).toBe(8);

    // 6. Paused capture refuses ack
    pauseCapture(dbs, selection);
    const pausedAck = consumeWorkspaceAck({ ackDir, dbs, selection, batchSize: 5 });
    expect(pausedAck).toMatchObject({ kind: "invalid", code: "ack_apply_failed", retryable: false });
  });

  it("probes absent ack dir and absent ack file without error", () => {
    const dir = makePrivateDir();
    expect(probeWorkspaceAckFingerprint(path.join(dir, "missing-dir"), WORKSPACE_KEY).kind).toBe("absent");
    expect(probeWorkspaceAckFingerprint(dir, WORKSPACE_KEY).kind).toBe("absent");
  });
});
