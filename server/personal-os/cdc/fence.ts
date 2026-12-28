import { createHmac, randomBytes, timingSafeEqual } from "node:crypto";
import {
  closeSync,
  constants as fsConstants,
  existsSync,
  fstatSync,
  fsyncSync,
  linkSync,
  lstatSync,
  openSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeSync,
} from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { createPersonalApp } from "../index.ts";
import {
  CDC_ACK_DIR_ENV,
  parseAckBindingBytes,
  validateAckDirSecurity,
  validateAckFileSecurity,
} from "./ack.ts";
import { readCapture } from "./capture.ts";
import { verifyWorkspaceIdentity } from "./control.ts";
import { drainForHandoff } from "./drain.ts";
import { assertCdcSelection, type CdcDatabases, type CdcSelection, type CdcWatermark } from "./types.ts";

export const CDC_HANDOFF_DIR_ENV = "NEX_CORE_CDC_HANDOFF_DIR";
export const FREEZE_REQUEST_VERSION = "nex-freeze-v1";
export const FROZEN_RECEIPT_VERSION = "nex-frozen-v1";
export const WORKSPACE_FENCE_VERSION = "nex-fence-v1";
export const WORKSPACE_FENCE_FILENAME = ".nex-handoff-fence";

const HANDOFF_KEY_BYTES = 32;
const MAX_BINDING_BYTES = 256;
const MAX_REQUEST_BYTES = 1024;
const MAX_FROZEN_BYTES = 1024;
const MAX_FENCE_FILE_BYTES = 512;
const HEX_32_RE = /^[0-9a-f]{32}$/;
const HEX_64_RE = /^[0-9a-f]{64}$/;
const UUID_LOWER_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const ZERO_UUID = "00000000-0000-0000-0000-000000000000";
const STRICT_UINT_RE = /^(?:0|[1-9][0-9]*)$/;
const STRICT_POS_INT_RE = /^[1-9][0-9]*$/;

export type HandoffApp = Awaited<ReturnType<typeof createPersonalApp>>;

export type CdcFenceErrorCode =
  | "invalid_handoff_dir"
  | "fence_unsafe_permissions"
  | "fence_unreadable"
  | "fence_invalid_key"
  | "fence_invalid_request"
  | "fence_invalid_signature"
  | "fence_binding_mismatch"
  | "fence_not_authorized"
  | "fence_root_unsupported"
  | "fence_busy"
  | "fence_drain_failed"
  | "fence_watermark_failed"
  | "fence_persist_failed"
  | "fence_conflict";

export class CdcFenceError extends Error {
  readonly code: CdcFenceErrorCode;
  constructor(code: CdcFenceErrorCode) {
    super(`CDC fence error: ${code}`);
    this.name = "CdcFenceError";
    this.code = code;
  }
}

export interface CdcFenceFileStat {
  isFile(): boolean;
  isDirectory(): boolean;
  isSymbolicLink(): boolean;
  mode: number;
  uid: number;
  nlink: number;
  size: number;
  dev: number;
  ino: number;
  mtimeMs: number;
  ctimeMs: number;
}

export interface CdcFenceSecurityOptions {
  platform?: NodeJS.Platform;
  uid?: number;
}

export interface CdcFreezeRequest {
  version: typeof FREEZE_REQUEST_VERSION;
  workspaceKey: string;
  generation: string;
  shadowWid: string;
  cutId: string;
  cutEpoch: number;
  signature: string;
}

export interface CdcFrozenReceipt {
  version: typeof FROZEN_RECEIPT_VERSION;
  workspaceKey: string;
  generation: string;
  shadowWid: string;
  cutId: string;
  cutEpoch: number;
  coreSchema: number;
  coreSeq: number;
  runtimeSchema: number;
  runtimeSeq: number;
  signature: string;
}

export interface CdcWorkspaceFenceMarker {
  version: typeof WORKSPACE_FENCE_VERSION;
  workspaceKey: string;
  generation: string;
  shadowWid: string;
  cutId: string;
  cutEpoch: number;
}

export type PersistedFenceStatus =
  | { fenced: false }
  | { fenced: true; reason: "workspace_marker" | "handoff_frozen" };

export interface CdcFenceTarget {
  readonly id: string;
  readonly isRoot: boolean;
  readonly expectedKey?: string;
  readonly workspaceDir: string;
  readonly dbs: CdcDatabases;
  readonly app: HandoffApp;
  readonly isEligible: () => boolean;
  readonly inFlightCount: () => number;
  readonly beginAdmissionFreeze: () => void;
  readonly cancelAdmissionFreeze: () => void;
  readonly commitFrozen: () => Promise<void>;
}

export type CdcFenceOutcome =
  | { kind: "disabled" }
  | { kind: "idle" }
  | { kind: "busy" }
  | { kind: "frozen"; receipt: CdcFrozenReceipt }
  | { kind: "rejected"; code: CdcFenceErrorCode };

export interface HandoffFenceControllerOptions extends CdcFenceSecurityOptions {
  issuer: string;
  handoffDir?: string;
  ackDir?: string;
  listTargets: () => readonly CdcFenceTarget[];
  isSubjectDeleted: (subject: string) => boolean;
  getAuthorizedCapture: (workspaceKey: string) => CdcSelection | undefined;
  drain?: (app: HandoffApp, isRoot: boolean) => Promise<boolean>;
  readCaptureFn?: (dbs: CdcDatabases, selection: CdcSelection) => { core: CdcWatermark; runtime: CdcWatermark };
  verifyClosedDbs?: (
    workspaceDir: string,
    selection: CdcSelection,
  ) => { core: CdcWatermark; runtime: CdcWatermark } | undefined;
  log?: (level: "warn" | "error", code: CdcFenceErrorCode) => void;
}

export interface HandoffFenceController {
  readonly enabled: boolean;
  checkPersistedFence(workspaceKey: string, workspaceDir: string): PersistedFenceStatus;
  poll(): Promise<void>;
  drainPending(): Promise<void>;
  close(): void;
}

function assertPrintableAsciiLf(bytes: Buffer, code: CdcFenceErrorCode): void {
  for (let i = 0; i < bytes.byteLength; i++) {
    const b = bytes[i]!;
    if (b !== 0x0a && (b < 0x20 || b > 0x7e)) {
      throw new CdcFenceError(code);
    }
  }
}

function parseStrictNonNegativeInt(token: string, code: CdcFenceErrorCode): number {
  if (!STRICT_UINT_RE.test(token)) throw new CdcFenceError(code);
  const value = Number(token);
  if (!Number.isSafeInteger(value) || value < 0 || String(value) !== token) {
    throw new CdcFenceError(code);
  }
  return value;
}

function parseStrictPositiveInt(token: string, code: CdcFenceErrorCode): number {
  if (!STRICT_POS_INT_RE.test(token)) throw new CdcFenceError(code);
  const value = Number(token);
  if (!Number.isSafeInteger(value) || value < 1 || String(value) !== token) {
    throw new CdcFenceError(code);
  }
  return value;
}

function isNonZeroLowerUuid(value: string): boolean {
  return UUID_LOWER_RE.test(value) && value !== ZERO_UUID;
}

function verifySignedTwoLines(bytes: Buffer, keyBytes: Buffer, maxBytes: number): { line1: string; signature: string } {
  if (keyBytes.byteLength !== HANDOFF_KEY_BYTES) {
    throw new CdcFenceError("fence_invalid_key");
  }
  if (bytes.byteLength === 0 || bytes.byteLength > maxBytes) {
    throw new CdcFenceError("fence_invalid_request");
  }
  assertPrintableAsciiLf(bytes, "fence_invalid_request");
  const nl1 = bytes.indexOf(0x0a);
  if (nl1 <= 0) throw new CdcFenceError("fence_invalid_request");
  const nl2 = bytes.indexOf(0x0a, nl1 + 1);
  if (nl2 <= nl1 + 1 || nl2 !== bytes.byteLength - 1) {
    throw new CdcFenceError("fence_invalid_request");
  }
  const line1WithLf = bytes.subarray(0, nl1 + 1);
  const line1 = bytes.subarray(0, nl1).toString("ascii");
  const signature = bytes.subarray(nl1 + 1, nl2).toString("ascii");
  if (!HEX_64_RE.test(signature)) {
    throw new CdcFenceError("fence_invalid_request");
  }
  const expectedMac = createHmac("sha256", keyBytes).update(line1WithLf).digest();
  const providedMac = Buffer.from(signature, "hex");
  if (expectedMac.byteLength !== providedMac.byteLength || !timingSafeEqual(expectedMac, providedMac)) {
    throw new CdcFenceError("fence_invalid_signature");
  }
  return { line1, signature };
}

export function parseFreezeRequestBytes(
  bytes: Buffer,
  keyBytes: Buffer,
  expected: { workspaceKey: string; generation: string; shadowWid: string },
): CdcFreezeRequest {
  const { line1, signature } = verifySignedTwoLines(bytes, keyBytes, MAX_REQUEST_BYTES);
  const tokens = line1.split(" ");
  if (tokens.length !== 6) {
    throw new CdcFenceError("fence_invalid_request");
  }
  const [version, workspaceKey, generation, shadowWid, cutId, cutEpochRaw] = tokens as [
    string,
    string,
    string,
    string,
    string,
    string,
  ];
  if (
    version !== FREEZE_REQUEST_VERSION
    || !HEX_64_RE.test(workspaceKey)
    || !HEX_32_RE.test(generation)
    || !isNonZeroLowerUuid(shadowWid)
    || !isNonZeroLowerUuid(cutId)
  ) {
    throw new CdcFenceError("fence_invalid_request");
  }
  const cutEpoch = parseStrictPositiveInt(cutEpochRaw, "fence_invalid_request");
  if (
    workspaceKey !== expected.workspaceKey
    || generation !== expected.generation
    || shadowWid !== expected.shadowWid
  ) {
    throw new CdcFenceError("fence_binding_mismatch");
  }
  return {
    version: FREEZE_REQUEST_VERSION,
    workspaceKey,
    generation,
    shadowWid,
    cutId,
    cutEpoch,
    signature,
  };
}

export function formatAndSignFrozenReceipt(
  keyBytes: Buffer,
  data: Omit<CdcFrozenReceipt, "version" | "signature">,
): Buffer {
  if (keyBytes.byteLength !== HANDOFF_KEY_BYTES) {
    throw new CdcFenceError("fence_invalid_key");
  }
  if (
    !HEX_64_RE.test(data.workspaceKey)
    || !HEX_32_RE.test(data.generation)
    || !isNonZeroLowerUuid(data.shadowWid)
    || !isNonZeroLowerUuid(data.cutId)
    || !Number.isSafeInteger(data.cutEpoch)
    || data.cutEpoch < 1
    || !Number.isSafeInteger(data.coreSchema)
    || data.coreSchema < 0
    || !Number.isSafeInteger(data.coreSeq)
    || data.coreSeq < 0
    || !Number.isSafeInteger(data.runtimeSchema)
    || data.runtimeSchema < 0
    || !Number.isSafeInteger(data.runtimeSeq)
    || data.runtimeSeq < 0
  ) {
    throw new CdcFenceError("fence_persist_failed");
  }
  const line1WithLf = `${[
    FROZEN_RECEIPT_VERSION,
    data.workspaceKey,
    data.generation,
    data.shadowWid,
    data.cutId,
    String(data.cutEpoch),
    String(data.coreSchema),
    String(data.coreSeq),
    String(data.runtimeSchema),
    String(data.runtimeSeq),
  ].join(" ")}\n`;
  const mac = createHmac("sha256", keyBytes).update(line1WithLf, "ascii").digest("hex");
  return Buffer.from(`${line1WithLf}${mac}\n`, "ascii");
}

export function verifyAndParseFrozenBytes(bytes: Buffer, keyBytes: Buffer): CdcFrozenReceipt {
  const { line1, signature } = verifySignedTwoLines(bytes, keyBytes, MAX_FROZEN_BYTES);
  const tokens = line1.split(" ");
  if (tokens.length !== 10) {
    throw new CdcFenceError("fence_conflict");
  }
  const [
    version,
    workspaceKey,
    generation,
    shadowWid,
    cutId,
    cutEpochRaw,
    coreSchemaRaw,
    coreSeqRaw,
    runtimeSchemaRaw,
    runtimeSeqRaw,
  ] = tokens as [string, string, string, string, string, string, string, string, string, string];
  if (
    version !== FROZEN_RECEIPT_VERSION
    || !HEX_64_RE.test(workspaceKey)
    || !HEX_32_RE.test(generation)
    || !isNonZeroLowerUuid(shadowWid)
    || !isNonZeroLowerUuid(cutId)
  ) {
    throw new CdcFenceError("fence_conflict");
  }
  return {
    version: FROZEN_RECEIPT_VERSION,
    workspaceKey,
    generation,
    shadowWid,
    cutId,
    cutEpoch: parseStrictPositiveInt(cutEpochRaw, "fence_conflict"),
    coreSchema: parseStrictNonNegativeInt(coreSchemaRaw, "fence_conflict"),
    coreSeq: parseStrictNonNegativeInt(coreSeqRaw, "fence_conflict"),
    runtimeSchema: parseStrictNonNegativeInt(runtimeSchemaRaw, "fence_conflict"),
    runtimeSeq: parseStrictNonNegativeInt(runtimeSeqRaw, "fence_conflict"),
    signature,
  };
}

export function formatWorkspaceFenceMarker(data: Omit<CdcWorkspaceFenceMarker, "version">): Buffer {
  if (
    !HEX_64_RE.test(data.workspaceKey)
    || !HEX_32_RE.test(data.generation)
    || !isNonZeroLowerUuid(data.shadowWid)
    || !isNonZeroLowerUuid(data.cutId)
    || !Number.isSafeInteger(data.cutEpoch)
    || data.cutEpoch < 1
  ) {
    throw new CdcFenceError("fence_persist_failed");
  }
  return Buffer.from(
    `${[
      WORKSPACE_FENCE_VERSION,
      data.workspaceKey,
      data.generation,
      data.shadowWid,
      data.cutId,
      String(data.cutEpoch),
    ].join(" ")}\n`,
    "ascii",
  );
}

export function parseWorkspaceFenceMarker(bytes: Buffer): CdcWorkspaceFenceMarker {
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_FENCE_FILE_BYTES) {
    throw new CdcFenceError("fence_conflict");
  }
  assertPrintableAsciiLf(bytes, "fence_conflict");
  const nl = bytes.indexOf(0x0a);
  if (nl <= 0 || nl !== bytes.byteLength - 1) {
    throw new CdcFenceError("fence_conflict");
  }
  const tokens = bytes.subarray(0, nl).toString("ascii").split(" ");
  if (tokens.length !== 6) {
    throw new CdcFenceError("fence_conflict");
  }
  const [version, workspaceKey, generation, shadowWid, cutId, cutEpochRaw] = tokens as [
    string,
    string,
    string,
    string,
    string,
    string,
  ];
  if (
    version !== WORKSPACE_FENCE_VERSION
    || !HEX_64_RE.test(workspaceKey)
    || !HEX_32_RE.test(generation)
    || !isNonZeroLowerUuid(shadowWid)
    || !isNonZeroLowerUuid(cutId)
  ) {
    throw new CdcFenceError("fence_conflict");
  }
  return {
    version: WORKSPACE_FENCE_VERSION,
    workspaceKey,
    generation,
    shadowWid,
    cutId,
    cutEpoch: parseStrictPositiveInt(cutEpochRaw, "fence_conflict"),
  };
}

export function validateHandoffDirSecurity(
  dirStat: CdcFenceFileStat,
  options?: CdcFenceSecurityOptions,
): void {
  if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) {
    throw new CdcFenceError("fence_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  if (platform !== "win32") {
    const uid = options?.uid ?? (typeof process.getuid === "function" ? process.getuid() : undefined);
    if (uid !== undefined && dirStat.uid !== uid && dirStat.uid !== 0) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
    if ((dirStat.mode & 0o077) !== 0) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
  }
}

export function validateHandoffFileSecurity(
  fileStat: CdcFenceFileStat,
  dirStat: CdcFenceFileStat,
  maxBytes: number,
  options?: CdcFenceSecurityOptions,
): void {
  validateHandoffDirSecurity(dirStat, options);
  if (fileStat.isSymbolicLink() || !fileStat.isFile() || fileStat.size > maxBytes) {
    throw new CdcFenceError("fence_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  if (platform !== "win32") {
    const uid = options?.uid ?? (typeof process.getuid === "function" ? process.getuid() : undefined);
    if (uid !== undefined && fileStat.uid !== uid && fileStat.uid !== 0) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
    if ((fileStat.mode & 0o077) !== 0) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
    if (fileStat.nlink !== 1) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
  }
}

function statPart(st: CdcFenceFileStat): string {
  return `${st.dev}:${st.ino}:${st.size}:${st.mtimeMs}:${st.ctimeMs}:${st.mode}:${st.uid}:${st.nlink}`;
}

function readPrivateHandoffFile(
  filePath: string,
  dirStat: CdcFenceFileStat,
  maxBytes: number,
  missingCode: CdcFenceErrorCode,
  options?: CdcFenceSecurityOptions,
): { bytes: Buffer; stat: CdcFenceFileStat } {
  let lstat: CdcFenceFileStat;
  try {
    lstat = lstatSync(filePath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      throw new CdcFenceError(missingCode);
    }
    throw new CdcFenceError("fence_unreadable");
  }
  validateHandoffFileSecurity(lstat, dirStat, maxBytes, options);

  const platform = options?.platform ?? process.platform;
  const noFollow = platform !== "win32" && typeof fsConstants.O_NOFOLLOW === "number" ? fsConstants.O_NOFOLLOW : 0;
  let fd: number | undefined;
  try {
    fd = openSync(filePath, fsConstants.O_RDONLY | noFollow);
    const fdStat = fstatSync(fd);
    validateHandoffFileSecurity(fdStat, dirStat, maxBytes, options);
    if (platform !== "win32" && (fdStat.dev !== lstat.dev || fdStat.ino !== lstat.ino)) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
    const bytes = readFileSync(fd);
    if (bytes.byteLength > maxBytes) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
    return { bytes, stat: fdStat };
  } catch (error) {
    if (error instanceof CdcFenceError) throw error;
    const errCode = (error as NodeJS.ErrnoException)?.code;
    if (errCode === "ENOENT") throw new CdcFenceError(missingCode);
    if (errCode === "ELOOP") throw new CdcFenceError("fence_unsafe_permissions");
    throw new CdcFenceError("fence_unreadable");
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore close error on read-only fd
      }
    }
  }
}

function readAckBindingStrict(
  ackDir: string,
  workspaceKey: string,
  options?: CdcFenceSecurityOptions,
): { generation: string; targetWid: string } {
  if (!path.isAbsolute(ackDir) || ackDir.includes("\0")) {
    throw new CdcFenceError("fence_binding_mismatch");
  }
  let dirStat: CdcFenceFileStat;
  try {
    dirStat = lstatSync(ackDir);
  } catch {
    throw new CdcFenceError("fence_binding_mismatch");
  }
  try {
    validateAckDirSecurity(dirStat, options);
  } catch {
    throw new CdcFenceError("fence_unsafe_permissions");
  }
  const bindingPath = path.join(ackDir, `${workspaceKey}.binding`);
  let lstat: CdcFenceFileStat;
  try {
    lstat = lstatSync(bindingPath);
  } catch {
    throw new CdcFenceError("fence_binding_mismatch");
  }
  try {
    validateAckFileSecurity(lstat, dirStat, MAX_BINDING_BYTES, options);
  } catch {
    throw new CdcFenceError("fence_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  const noFollow = platform !== "win32" && typeof fsConstants.O_NOFOLLOW === "number" ? fsConstants.O_NOFOLLOW : 0;
  let fd: number | undefined;
  try {
    fd = openSync(bindingPath, fsConstants.O_RDONLY | noFollow);
    const fdStat = fstatSync(fd);
    validateAckFileSecurity(fdStat, dirStat, MAX_BINDING_BYTES, options);
    if (platform !== "win32" && (fdStat.dev !== lstat.dev || fdStat.ino !== lstat.ino)) {
      throw new CdcFenceError("fence_unsafe_permissions");
    }
    const bytes = readFileSync(fd);
    return parseAckBindingBytes(bytes);
  } catch (error) {
    if (error instanceof CdcFenceError) throw error;
    throw new CdcFenceError("fence_binding_mismatch");
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore close error
      }
    }
  }
}

function syncFenceDirectory(dirPath: string): void {
  if (process.platform === "win32") return;
  let fd: number | undefined;
  try {
    fd = openSync(dirPath, fsConstants.O_RDONLY);
    fsyncSync(fd);
  } catch {
    throw new CdcFenceError("fence_persist_failed");
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore close error
      }
    }
  }
}

export function writeImmutablePrivateFile(targetPath: string, content: Buffer): void {
  try {
    lstatSync(targetPath);
    throw new CdcFenceError("fence_conflict");
  } catch (error) {
    if (error instanceof CdcFenceError) throw error;
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") {
      throw new CdcFenceError("fence_persist_failed");
    }
  }

  const dirPath = path.dirname(targetPath);
  const tmpPath = path.join(dirPath, `.tmp.${path.basename(targetPath)}.${randomBytes(8).toString("hex")}`);
  let fd: number | undefined;
  let tmpCreated = false;
  try {
    fd = openSync(tmpPath, fsConstants.O_WRONLY | fsConstants.O_CREAT | fsConstants.O_EXCL, 0o600);
    tmpCreated = true;
    let offset = 0;
    while (offset < content.byteLength) {
      offset += writeSync(fd, content, offset, content.byteLength - offset);
    }
    fsyncSync(fd);
    closeSync(fd);
    fd = undefined;

    try {
      linkSync(tmpPath, targetPath);
      unlinkSync(tmpPath);
      tmpCreated = false;
    } catch (error) {
      const code = (error as NodeJS.ErrnoException)?.code;
      if (code === "EEXIST") {
        throw new CdcFenceError("fence_conflict");
      }
      if (process.platform === "win32" && (code === "EPERM" || code === "EXDEV")) {
        if (existsSync(targetPath)) {
          throw new CdcFenceError("fence_conflict");
        }
        renameSync(tmpPath, targetPath);
        tmpCreated = false;
      } else {
        throw new CdcFenceError("fence_persist_failed");
      }
    }
    syncFenceDirectory(dirPath);
  } catch (error) {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore
      }
    }
    if (tmpCreated) {
      try {
        unlinkSync(tmpPath);
      } catch {
        // ignore
      }
    }
    if (error instanceof CdcFenceError) throw error;
    throw new CdcFenceError("fence_persist_failed");
  }
}

export function hasWorkspaceFenceMarker(workspaceDir: string): boolean {
  const markerPath = path.join(workspaceDir, WORKSPACE_FENCE_FILENAME);
  try {
    lstatSync(markerPath);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException)?.code !== "ENOENT";
  }
}

export function checkPersistedWorkspaceFence(
  workspaceDir: string,
  workspaceKey: string,
  handoffDir?: string,
): PersistedFenceStatus {
  if (!HEX_64_RE.test(workspaceKey)) {
    return { fenced: true, reason: "workspace_marker" };
  }
  const markerPath = path.join(workspaceDir, WORKSPACE_FENCE_FILENAME);
  try {
    lstatSync(markerPath);
    return { fenced: true, reason: "workspace_marker" };
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") {
      return { fenced: true, reason: "workspace_marker" };
    }
  }
  const trimmedDir = handoffDir?.trim();
  if (trimmedDir && path.isAbsolute(trimmedDir) && !trimmedDir.includes("\0")) {
    const frozenPath = path.join(trimmedDir, `${workspaceKey}.frozen`);
    try {
      lstatSync(frozenPath);
      return { fenced: true, reason: "handoff_frozen" };
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") {
        return { fenced: true, reason: "handoff_frozen" };
      }
    }
  }
  return { fenced: false };
}

function defaultVerifyClosedDbs(
  workspaceDir: string,
  selection: CdcSelection,
  readFn: (dbs: CdcDatabases, selection: CdcSelection) => { core: CdcWatermark; runtime: CdcWatermark },
): { core: CdcWatermark; runtime: CdcWatermark } | undefined {
  const corePath = path.join(workspaceDir, "core.db");
  const runtimePath = path.join(workspaceDir, "runtime.db");
  for (const file of [corePath, runtimePath]) {
    const stat = lstatSync(file);
    if (!stat.isFile() || stat.isSymbolicLink() || stat.nlink !== 1) throw new CdcFenceError("fence_watermark_failed");
  }
  let coreDb: DatabaseSync | undefined;
  let runtimeDb: DatabaseSync | undefined;
  try {
    coreDb = new DatabaseSync(corePath, { readOnly: true });
    runtimeDb = new DatabaseSync(runtimePath, { readOnly: true });
    return readFn({ core: coreDb, runtime: runtimeDb }, selection);
  } finally {
    try {
      runtimeDb?.close();
    } catch {
      // ignore
    }
    try {
      coreDb?.close();
    } catch {
      // ignore
    }
  }
}

function defaultLog(level: "warn" | "error", code: CdcFenceErrorCode): void {
  if (level === "error") console.error("[cdc-fence]", code);
  else console.warn("[cdc-fence]", code);
}

function watermarksEqual(
  a: { core: CdcWatermark; runtime: CdcWatermark },
  b: { core: CdcWatermark; runtime: CdcWatermark },
): boolean {
  return (
    a.core.workspace_key === b.core.workspace_key
    && a.core.generation === b.core.generation
    && a.core.schema_version === b.core.schema_version
    && a.core.seq === b.core.seq
    && a.runtime.workspace_key === b.runtime.workspace_key
    && a.runtime.generation === b.runtime.generation
    && a.runtime.schema_version === b.runtime.schema_version
    && a.runtime.seq === b.runtime.seq
  );
}

export function createHandoffFenceController(options: HandoffFenceControllerOptions): HandoffFenceController {
  const rawHandoffDir = options.handoffDir !== undefined ? options.handoffDir : process.env[CDC_HANDOFF_DIR_ENV];
  const configured = rawHandoffDir !== undefined && rawHandoffDir.trim() !== "";
  const rawAckDir = options.ackDir !== undefined ? options.ackDir : process.env[CDC_ACK_DIR_ENV];
  const drain = options.drain ?? drainForHandoff;
  const readCaptureFn = options.readCaptureFn ?? readCapture;
  const log = options.log ?? defaultLog;
  const securityOptions: CdcFenceSecurityOptions = {
    ...(options.platform !== undefined ? { platform: options.platform } : {}),
    ...(options.uid !== undefined ? { uid: options.uid } : {}),
  };

  let closed = false;
  let polling: Promise<void> | undefined;
  let lastDirError: string | undefined;
  const inProgressKeys = new Set<string>();
  const rejectedRequestFingerprints = new Map<string, string>();
  const loggedErrorByKey = new Map<string, string>();

  function emitError(key: string, level: "warn" | "error", code: CdcFenceErrorCode, fp: string): void {
    const tag = `${code}:${fp}`;
    if (loggedErrorByKey.get(key) === tag) return;
    loggedErrorByKey.set(key, tag);
    log(level, code);
  }

  async function processTarget(
    target: CdcFenceTarget,
    workspaceKey: string,
    handoffDir: string,
    handoffDirStat: CdcFenceFileStat,
    ackDir: string,
  ): Promise<CdcFenceOutcome> {
    if (closed || inProgressKeys.has(workspaceKey)) return { kind: "idle" };
    const reqPath = path.join(handoffDir, `${workspaceKey}.request`);
    let reqLstat: CdcFenceFileStat;
    try {
      reqLstat = lstatSync(reqPath);
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
        rejectedRequestFingerprints.delete(workspaceKey);
        loggedErrorByKey.delete(workspaceKey);
        return { kind: "idle" };
      }
      emitError(workspaceKey, "warn", "fence_unreadable", "req:err");
      return { kind: "rejected", code: "fence_unreadable" };
    }

    const reqFp = `${statPart(handoffDirStat)}|${statPart(reqLstat)}`;
    if (rejectedRequestFingerprints.get(workspaceKey) === reqFp) {
      return { kind: "idle" };
    }

    const selection = options.getAuthorizedCapture(workspaceKey);
    if (!selection) {
      emitError(workspaceKey, "warn", "fence_not_authorized", reqFp);
      return { kind: "rejected", code: "fence_not_authorized" };
    }
    try {
      assertCdcSelection(selection);
    } catch {
      emitError(workspaceKey, "warn", "fence_not_authorized", reqFp);
      return { kind: "rejected", code: "fence_not_authorized" };
    }

    if (target.isRoot) {
      rejectedRequestFingerprints.set(workspaceKey, reqFp);
      emitError(workspaceKey, "error", "fence_root_unsupported", reqFp);
      return { kind: "rejected", code: "fence_root_unsupported" };
    }

    let keyBytes: Buffer | undefined;
    let request: CdcFreezeRequest;
    try {
      const binding = readAckBindingStrict(ackDir, workspaceKey, securityOptions);
      if (binding.generation !== selection.generation) {
        throw new CdcFenceError("fence_binding_mismatch");
      }
      const keyPath = path.join(handoffDir, `${workspaceKey}.handoff-key`);
      const keyFile = readPrivateHandoffFile(keyPath, handoffDirStat, HANDOFF_KEY_BYTES * 2, "fence_invalid_key", securityOptions);
      keyBytes = keyFile.bytes;
      if (keyBytes.byteLength !== HANDOFF_KEY_BYTES) {
        throw new CdcFenceError("fence_invalid_key");
      }

      const reqFile = readPrivateHandoffFile(reqPath, handoffDirStat, MAX_REQUEST_BYTES, "fence_invalid_request", securityOptions);
      request = parseFreezeRequestBytes(reqFile.bytes, keyBytes, {
        workspaceKey,
        generation: selection.generation,
        shadowWid: binding.targetWid,
      });
    } catch (error) {
      keyBytes?.fill(0);
      const code = error instanceof CdcFenceError ? error.code : "fence_unreadable";
      rejectedRequestFingerprints.set(workspaceKey, reqFp);
      emitError(workspaceKey, "warn", code, reqFp);
      return { kind: "rejected", code };
    }

    try {
      return await freezeAuthorized(target, selection, request, keyBytes, handoffDir, ackDir, reqFp);
    } finally {
      keyBytes.fill(0);
    }
  }

  async function freezeAuthorized(
    target: CdcFenceTarget, selection: CdcSelection, request: CdcFreezeRequest, keyBytes: Buffer,
    handoffDir: string, ackDir: string, reqFp: string,
  ): Promise<CdcFenceOutcome> {
    const { workspaceKey } = request;
    const frozenPath = path.join(handoffDir, `${workspaceKey}.frozen`);
    const markerPath = path.join(target.workspaceDir, WORKSPACE_FENCE_FILENAME);
    // A receipt from an earlier process cannot prove this running app drained.
    if (checkPersistedWorkspaceFence(target.workspaceDir, workspaceKey, handoffDir).fenced) {
      emitError(workspaceKey, "error", "fence_conflict", reqFp);
      return { kind: "rejected", code: "fence_conflict" };
    }
    function stillApproved(): boolean {
      const live = options.getAuthorizedCapture(workspaceKey);
      if (closed || !live || live.generation !== selection.generation || live.maxEvents !== selection.maxEvents) return false;
      const dir = lstatSync(handoffDir);
      const binding = readAckBindingStrict(ackDir, workspaceKey, securityOptions);
      if (binding.targetWid !== request.shadowWid || binding.generation !== request.generation) return false;
      const key = readPrivateHandoffFile(path.join(handoffDir, `${workspaceKey}.handoff-key`), dir, HANDOFF_KEY_BYTES, "fence_invalid_key", securityOptions);
      try {
        if (key.bytes.length !== keyBytes.length || !timingSafeEqual(key.bytes, keyBytes)) return false;
        const req = readPrivateHandoffFile(path.join(handoffDir, `${workspaceKey}.request`), dir, MAX_REQUEST_BYTES, "fence_invalid_request", securityOptions);
        const current = parseFreezeRequestBytes(req.bytes, keyBytes, request);
        return current.cutId === request.cutId && current.cutEpoch === request.cutEpoch;
      } finally {
        key.bytes.fill(0);
      }
    }

    if (target.inFlightCount() > 0) {
      return { kind: "busy" };
    }

    inProgressKeys.add(workspaceKey);
    let admissionFrozen = false;
    let markerPersisted = false;
    function cancelIfRunning() {
      admissionFrozen = false;
      if (!target.app.handoff?.hasStoppedAdmission()) target.cancelAdmissionFreeze();
    }
    try {
      target.beginAdmissionFreeze();
      admissionFrozen = true;

      if (closed || !target.isEligible() || target.inFlightCount() > 0) {
        cancelIfRunning();
        return { kind: "busy" };
      }

      let drained = false;
      try {
        if (!stillApproved()) throw new CdcFenceError("fence_not_authorized");
        readCaptureFn(target.dbs, selection);
        drained = await drain(target.app, false);
      } catch {
        cancelIfRunning();
        emitError(workspaceKey, "warn", "fence_drain_failed", reqFp);
        return { kind: "rejected", code: "fence_drain_failed" };
      }
      if (!drained) {
        cancelIfRunning();
        return { kind: "busy" };
      }

      // A successful drain may already have retired local resources. Never
      // reopen admission to this instance on a later validation or disk error.
      admissionFrozen = false;
      const owner = verifyWorkspaceIdentity(target.dbs.core, options.issuer, workspaceKey);
      if (!target.isEligible() || target.inFlightCount() > 0 || !owner.ok || options.isSubjectDeleted(owner.subject) || !stillApproved()) {
        emitError(workspaceKey, "error", "fence_not_authorized", reqFp);
        return { kind: "rejected", code: "fence_not_authorized" };
      }

      let wm1: { core: CdcWatermark; runtime: CdcWatermark };
      try {
        wm1 = readCaptureFn(target.dbs, selection);
        if (
          wm1.core.workspace_key !== workspaceKey
          || wm1.runtime.workspace_key !== workspaceKey
          || wm1.core.generation !== selection.generation
          || wm1.runtime.generation !== selection.generation
        ) {
          throw new CdcFenceError("fence_watermark_failed");
        }
      } catch {
        emitError(workspaceKey, "error", "fence_watermark_failed", reqFp);
        return { kind: "rejected", code: "fence_watermark_failed" };
      }

      try {
        writeImmutablePrivateFile(
          markerPath,
          formatWorkspaceFenceMarker({
            workspaceKey: request.workspaceKey,
            generation: request.generation,
            shadowWid: request.shadowWid,
            cutId: request.cutId,
            cutEpoch: request.cutEpoch,
          }),
        );
        markerPersisted = true;
      } catch (error) {
        const code = error instanceof CdcFenceError ? error.code : "fence_persist_failed";
        emitError(workspaceKey, "error", code, reqFp);
        return { kind: "rejected", code };
      }

      // Re-verify live watermarks before closing so no stray write slipped in during marker persistence.
      try {
        const wm2 = readCaptureFn(target.dbs, selection);
        if (!watermarksEqual(wm1, wm2)) {
          throw new CdcFenceError("fence_watermark_failed");
        }
      } catch {
        emitError(workspaceKey, "error", "fence_watermark_failed", reqFp);
        try {
          await target.commitFrozen();
        } catch {
          // workspace stays fenced on disk
        }
        return { kind: "rejected", code: "fence_watermark_failed" };
      }

      // Permanently detach and close the drained child workspace so SQLite handles close cleanly.
      try {
        await target.commitFrozen();
      } catch {
        emitError(workspaceKey, "error", "fence_persist_failed", reqFp);
        return { kind: "rejected", code: "fence_persist_failed" };
      }

      // Verify closed SQLite DB watermarks when backed by disk files before signing immutable .frozen.
      try {
        const closedWm = options.verifyClosedDbs
          ? options.verifyClosedDbs(target.workspaceDir, selection)
          : defaultVerifyClosedDbs(target.workspaceDir, selection, readCaptureFn);
        if (!closedWm || !watermarksEqual(wm1, closedWm)) {
          throw new CdcFenceError("fence_watermark_failed");
        }
      } catch {
        emitError(workspaceKey, "error", "fence_watermark_failed", reqFp);
        return { kind: "rejected", code: "fence_watermark_failed" };
      }

      if (!stillApproved() || options.isSubjectDeleted(owner.subject)) {
        emitError(workspaceKey, "error", "fence_not_authorized", reqFp);
        return { kind: "rejected", code: "fence_not_authorized" };
      }
      const frozenBytes = formatAndSignFrozenReceipt(keyBytes, {
        workspaceKey: request.workspaceKey,
        generation: request.generation,
        shadowWid: request.shadowWid,
        cutId: request.cutId,
        cutEpoch: request.cutEpoch,
        coreSchema: wm1.core.schema_version,
        coreSeq: wm1.core.seq,
        runtimeSchema: wm1.runtime.schema_version,
        runtimeSeq: wm1.runtime.seq,
      });

      try {
        writeImmutablePrivateFile(frozenPath, frozenBytes);
      } catch (error) {
        const code = error instanceof CdcFenceError ? error.code : "fence_persist_failed";
        emitError(workspaceKey, "error", code, reqFp);
        return { kind: "rejected", code };
      }

      const receipt = verifyAndParseFrozenBytes(frozenBytes, keyBytes);
      rejectedRequestFingerprints.delete(workspaceKey);
      loggedErrorByKey.delete(workspaceKey);
      return { kind: "frozen", receipt };
    } catch {
      if (admissionFrozen && !markerPersisted) {
        try {
          cancelIfRunning();
        } catch {
          // ignore
        }
      }
      emitError(workspaceKey, "error", "fence_persist_failed", reqFp);
      return { kind: "rejected", code: "fence_persist_failed" };
    } finally {
      inProgressKeys.delete(workspaceKey);
    }
  }

  async function runPoll(): Promise<void> {
    if (closed || !configured) return;
    const handoffDir = rawHandoffDir.trim();
    if (!path.isAbsolute(handoffDir) || handoffDir.includes("\0")) {
      if (lastDirError !== "invalid_handoff_dir") {
        lastDirError = "invalid_handoff_dir";
        log("warn", "invalid_handoff_dir");
      }
      return;
    }
    const ackDir = rawAckDir?.trim() ?? "";

    let handoffDirStat: CdcFenceFileStat;
    try {
      handoffDirStat = lstatSync(handoffDir);
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
        lastDirError = undefined;
        return;
      }
      if (lastDirError !== "fence_unreadable") {
        lastDirError = "fence_unreadable";
        log("warn", "fence_unreadable");
      }
      return;
    }

    try {
      validateHandoffDirSecurity(handoffDirStat, securityOptions);
    } catch {
      const fp = `unsafe:${statPart(handoffDirStat)}`;
      if (lastDirError !== fp) {
        lastDirError = fp;
        log("warn", "fence_unsafe_permissions");
      }
      return;
    }
    lastDirError = undefined;

    const targets = options.listTargets();
    const verifiedByTarget = new Map<CdcFenceTarget, { workspaceKey: string; subject: string }>();
    const seenKeys = new Set<string>();
    const duplicateKeys = new Set<string>();

    for (const target of targets) {
      if (closed) return;
      if (!target.isEligible()) continue;
      const verified = verifyWorkspaceIdentity(
        target.dbs.core,
        options.issuer,
        target.isRoot ? undefined : target.expectedKey,
      );
      if (!verified.ok) continue;
      let deleted = false;
      try {
        deleted = options.isSubjectDeleted(verified.subject);
      } catch {
        deleted = true;
      }
      if (deleted) continue;
      if (seenKeys.has(verified.workspaceKey)) {
        duplicateKeys.add(verified.workspaceKey);
      } else {
        seenKeys.add(verified.workspaceKey);
      }
      verifiedByTarget.set(target, { workspaceKey: verified.workspaceKey, subject: verified.subject });
    }

    for (const target of targets) {
      if (closed) break;
      const verified = verifiedByTarget.get(target);
      if (!verified || duplicateKeys.has(verified.workspaceKey)) continue;
      await processTarget(target, verified.workspaceKey, handoffDir, handoffDirStat, ackDir);
    }
  }

  function poll(): Promise<void> {
    if (closed || !configured) return Promise.resolve();
    if (polling) return polling;
    polling = runPoll()
      .catch(() => {
        log("error", "fence_persist_failed");
      })
      .finally(() => {
        polling = undefined;
      });
    return polling;
  }

  function checkPersistedFence(workspaceKey: string, workspaceDir: string): PersistedFenceStatus {
    return checkPersistedWorkspaceFence(workspaceDir, workspaceKey, configured ? rawHandoffDir.trim() : undefined);
  }

  async function drainPending(): Promise<void> {
    if (polling) {
      await polling.catch(() => {});
    }
  }

  function close(): void {
    closed = true;
  }

  return {
    get enabled() {
      return configured;
    },
    checkPersistedFence,
    poll,
    drainPending,
    close,
  };
}
