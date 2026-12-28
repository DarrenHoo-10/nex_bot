import { createHmac, timingSafeEqual } from "node:crypto";
import { closeSync, constants as fsConstants, fstatSync, lstatSync, openSync, readFileSync } from "node:fs";
import path from "node:path";
import {
  acknowledgeCapturePair,
  CdcCaptureError,
  type CdcAckOptions,
  type CdcAckProgress,
} from "./capture.ts";
import { assertCdcSelection, type CdcDatabases, type CdcSelection, type CdcWatermark } from "./types.ts";

export const CDC_ACK_DIR_ENV = "NEX_CORE_CDC_ACK_DIR";
export const CDC_ACK_VERSION = "nex-cdc-ack-v1";
export const DEFAULT_ACK_BATCH_SIZE = 500;
export const MAX_ACK_BATCH_SIZE = 10_000;

const ACK_KEY_BYTES = 32;
const MAX_BINDING_BYTES = 256;
const MAX_ACK_BYTES = 1024;
const HEX_32_RE = /^[0-9a-f]{32}$/;
const HEX_64_RE = /^[0-9a-f]{64}$/;
const UUID_LOWER_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const STRICT_UINT_RE = /^(?:0|[1-9][0-9]*)$/;

export type CdcAckErrorCode =
  | "invalid_ack_dir"
  | "ack_unsafe_permissions"
  | "ack_unreadable"
  | "ack_invalid_key"
  | "ack_invalid_binding"
  | "ack_invalid_format"
  | "ack_invalid_signature"
  | "ack_binding_mismatch"
  | "ack_apply_failed";

export class CdcAckError extends Error {
  readonly code: CdcAckErrorCode;
  constructor(code: CdcAckErrorCode) {
    super(`CDC ack error: ${code}`);
    this.name = "CdcAckError";
    this.code = code;
  }
}

export interface CdcAckFileStat {
  isFile(): boolean;
  isDirectory(): boolean;
  isSymbolicLink(): boolean;
  mode: number;
  uid: number;
  size: number;
  dev: number;
  ino: number;
  mtimeMs: number;
  ctimeMs: number;
}

export interface CdcAckBinding {
  generation: string;
  targetWid: string;
}

export interface CdcAckReceipt {
  version: typeof CDC_ACK_VERSION;
  workspaceKey: string;
  generation: string;
  targetWid: string;
  batchId: string;
  payloadDigest: string;
  targetCommitReceipt: string;
  coreSchema: number;
  coreSeq: number;
  runtimeSchema: number;
  runtimeSeq: number;
  signature: string;
}

export type CdcAckProbeResult =
  | { kind: "absent"; fingerprint: string }
  | { kind: "present"; fingerprint: string }
  | { kind: "error" };

export type CdcAckConsumeResult =
  | { kind: "disabled" }
  | { kind: "absent"; fingerprint: string }
  | { kind: "invalid"; code: CdcAckErrorCode; fingerprint?: string; retryable?: boolean }
  | { kind: "applied"; fingerprint: string; progress: CdcAckProgress };

export interface CdcAckSecurityOptions {
  platform?: NodeJS.Platform;
  uid?: number;
}

export interface ConsumeWorkspaceAckOptions extends CdcAckSecurityOptions {
  ackDir: string | undefined;
  dbs: CdcDatabases;
  selection: CdcSelection;
  batchSize?: number;
  acknowledgePair?: (
    dbs: CdcDatabases,
    watermarks: { core: CdcWatermark; runtime: CdcWatermark },
    options?: CdcAckOptions,
  ) => CdcAckProgress;
}

function parseStrictNonNegativeSafeInt(token: string): number {
  if (!STRICT_UINT_RE.test(token)) {
    throw new CdcAckError("ack_invalid_format");
  }
  const value = Number(token);
  if (!Number.isSafeInteger(value) || value < 0 || String(value) !== token) {
    throw new CdcAckError("ack_invalid_format");
  }
  return value;
}

function assertPrintableAsciiLf(bytes: Buffer, errorCode: CdcAckErrorCode): void {
  for (let i = 0; i < bytes.byteLength; i++) {
    const b = bytes[i]!;
    if (b !== 0x0a && (b < 0x20 || b > 0x7e)) {
      throw new CdcAckError(errorCode);
    }
  }
}

export function parseAckBindingBytes(bytes: Buffer): CdcAckBinding {
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_BINDING_BYTES) {
    throw new CdcAckError("ack_invalid_binding");
  }
  assertPrintableAsciiLf(bytes, "ack_invalid_binding");
  const nl = bytes.indexOf(0x0a);
  if (nl <= 0 || nl !== bytes.byteLength - 1) {
    throw new CdcAckError("ack_invalid_binding");
  }
  const line = bytes.subarray(0, nl).toString("ascii");
  const tokens = line.split(" ");
  if (tokens.length !== 2) {
    throw new CdcAckError("ack_invalid_binding");
  }
  const [generation, targetWid] = tokens as [string, string];
  if (!HEX_32_RE.test(generation) || !UUID_LOWER_RE.test(targetWid)) {
    throw new CdcAckError("ack_invalid_binding");
  }
  return { generation, targetWid };
}

export function verifyAndParseAckBytes(
  bytes: Buffer,
  keyBytes: Buffer,
  expected: { workspaceKey: string; generation: string; targetWid: string },
): CdcAckReceipt {
  if (keyBytes.byteLength !== ACK_KEY_BYTES) {
    throw new CdcAckError("ack_invalid_key");
  }
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_ACK_BYTES) {
    throw new CdcAckError("ack_invalid_format");
  }
  assertPrintableAsciiLf(bytes, "ack_invalid_format");

  const nl1 = bytes.indexOf(0x0a);
  if (nl1 <= 0) {
    throw new CdcAckError("ack_invalid_format");
  }
  const nl2 = bytes.indexOf(0x0a, nl1 + 1);
  if (nl2 <= nl1 + 1 || nl2 !== bytes.byteLength - 1) {
    throw new CdcAckError("ack_invalid_format");
  }

  const line1WithLf = bytes.subarray(0, nl1 + 1);
  const line1 = bytes.subarray(0, nl1).toString("ascii");
  const signature = bytes.subarray(nl1 + 1, nl2).toString("ascii");
  if (!HEX_64_RE.test(signature)) {
    throw new CdcAckError("ack_invalid_format");
  }

  const expectedMac = createHmac("sha256", keyBytes).update(line1WithLf).digest();
  const providedMac = Buffer.from(signature, "hex");
  if (expectedMac.byteLength !== providedMac.byteLength || !timingSafeEqual(expectedMac, providedMac)) {
    throw new CdcAckError("ack_invalid_signature");
  }

  const tokens = line1.split(" ");
  if (tokens.length !== 11) {
    throw new CdcAckError("ack_invalid_format");
  }
  const [
    version,
    workspaceKey,
    generation,
    targetWid,
    batchId,
    payloadDigest,
    targetCommitReceipt,
    coreSchemaRaw,
    coreSeqRaw,
    runtimeSchemaRaw,
    runtimeSeqRaw,
  ] = tokens as [
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
    string,
  ];

  if (
    version !== CDC_ACK_VERSION
    || !HEX_64_RE.test(workspaceKey)
    || !HEX_32_RE.test(generation)
    || !UUID_LOWER_RE.test(targetWid)
    || !HEX_64_RE.test(batchId)
    || !HEX_64_RE.test(payloadDigest)
    || !HEX_64_RE.test(targetCommitReceipt)
  ) {
    throw new CdcAckError("ack_invalid_format");
  }

  const coreSchema = parseStrictNonNegativeSafeInt(coreSchemaRaw);
  const coreSeq = parseStrictNonNegativeSafeInt(coreSeqRaw);
  const runtimeSchema = parseStrictNonNegativeSafeInt(runtimeSchemaRaw);
  const runtimeSeq = parseStrictNonNegativeSafeInt(runtimeSeqRaw);

  if (
    workspaceKey !== expected.workspaceKey
    || generation !== expected.generation
    || targetWid !== expected.targetWid
  ) {
    throw new CdcAckError("ack_binding_mismatch");
  }

  return {
    version: CDC_ACK_VERSION,
    workspaceKey,
    generation,
    targetWid,
    batchId,
    payloadDigest,
    targetCommitReceipt,
    coreSchema,
    coreSeq,
    runtimeSchema,
    runtimeSeq,
    signature,
  };
}

export function validateAckDirSecurity(
  dirStat: CdcAckFileStat,
  options?: CdcAckSecurityOptions,
): void {
  if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) {
    throw new CdcAckError("ack_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  if (platform !== "win32") {
    const uid = options?.uid ?? (typeof process.getuid === "function" ? process.getuid() : undefined);
    if (uid !== undefined && dirStat.uid !== uid && dirStat.uid !== 0) {
      throw new CdcAckError("ack_unsafe_permissions");
    }
    if ((dirStat.mode & 0o077) !== 0) {
      throw new CdcAckError("ack_unsafe_permissions");
    }
  }
}

export function validateAckFileSecurity(
  fileStat: CdcAckFileStat,
  dirStat: CdcAckFileStat,
  maxBytes: number,
  options?: CdcAckSecurityOptions,
): void {
  validateAckDirSecurity(dirStat, options);
  if (fileStat.isSymbolicLink() || !fileStat.isFile() || fileStat.size > maxBytes) {
    throw new CdcAckError("ack_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  if (platform !== "win32") {
    const uid = options?.uid ?? (typeof process.getuid === "function" ? process.getuid() : undefined);
    if (uid !== undefined && fileStat.uid !== uid && fileStat.uid !== 0) {
      throw new CdcAckError("ack_unsafe_permissions");
    }
    if ((fileStat.mode & 0o077) !== 0) {
      throw new CdcAckError("ack_unsafe_permissions");
    }
  }
}

function statPart(st: CdcAckFileStat): string {
  return `${st.dev}:${st.ino}:${st.size}:${st.mtimeMs}:${st.ctimeMs}:${st.mode}:${st.uid}`;
}

function optionalStatPart(filePath: string): string {
  try {
    return statPart(lstatSync(filePath));
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return "absent";
    return "error";
  }
}

export function probeWorkspaceAckFingerprint(ackDir: string, workspaceKey: string): CdcAckProbeResult {
  if (!HEX_64_RE.test(workspaceKey) || !path.isAbsolute(ackDir) || ackDir.includes("\0")) {
    return { kind: "error" };
  }
  let dirStat: CdcAckFileStat;
  try {
    dirStat = lstatSync(ackDir);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      return { kind: "absent", fingerprint: "dir:absent" };
    }
    return { kind: "error" };
  }
  if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) {
    return { kind: "error" };
  }
  const dirPart = statPart(dirStat);
  const ackPath = path.join(ackDir, `${workspaceKey}.ack`);
  let ackStat: CdcAckFileStat;
  try {
    ackStat = lstatSync(ackPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      return { kind: "absent", fingerprint: `${dirPart}|ack:absent` };
    }
    return { kind: "error" };
  }
  const keyPart = optionalStatPart(path.join(ackDir, `${workspaceKey}.key`));
  const bindingPart = optionalStatPart(path.join(ackDir, `${workspaceKey}.binding`));
  return {
    kind: "present",
    fingerprint: `${dirPart}|${keyPart}|${bindingPart}|${statPart(ackStat)}`,
  };
}

function readPrivateFile(
  filePath: string,
  dirStat: CdcAckFileStat,
  maxBytes: number,
  missingCode: CdcAckErrorCode,
  options?: CdcAckSecurityOptions,
): { bytes: Buffer; stat: CdcAckFileStat } {
  let lstat: CdcAckFileStat;
  try {
    lstat = lstatSync(filePath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      throw new CdcAckError(missingCode);
    }
    throw new CdcAckError("ack_unreadable");
  }
  validateAckFileSecurity(lstat, dirStat, maxBytes, options);

  const platform = options?.platform ?? process.platform;
  const noFollow = platform !== "win32" && typeof fsConstants.O_NOFOLLOW === "number" ? fsConstants.O_NOFOLLOW : 0;
  let fd: number | undefined;
  let bytes: Buffer;
  try {
    fd = openSync(filePath, fsConstants.O_RDONLY | noFollow);
    const fdStat = fstatSync(fd);
    validateAckFileSecurity(fdStat, dirStat, maxBytes, options);
    if (platform !== "win32" && (fdStat.dev !== lstat.dev || fdStat.ino !== lstat.ino)) {
      throw new CdcAckError("ack_unsafe_permissions");
    }
    bytes = readFileSync(fd);
    if (bytes.byteLength > maxBytes) {
      throw new CdcAckError("ack_unsafe_permissions");
    }
    return { bytes, stat: fdStat };
  } catch (error) {
    if (error instanceof CdcAckError) throw error;
    const errCode = (error as NodeJS.ErrnoException)?.code;
    if (errCode === "ENOENT") throw new CdcAckError(missingCode);
    if (errCode === "ELOOP") throw new CdcAckError("ack_unsafe_permissions");
    throw new CdcAckError("ack_unreadable");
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

export function consumeWorkspaceAck(options: ConsumeWorkspaceAckOptions): CdcAckConsumeResult {
  if (options.ackDir === undefined || options.ackDir.trim() === "") {
    return { kind: "disabled" };
  }
  const ackDir = options.ackDir.trim();
  if (ackDir.includes("\0") || !path.isAbsolute(ackDir)) {
    return { kind: "invalid", code: "invalid_ack_dir" };
  }

  try {
    assertCdcSelection(options.selection);
  } catch {
    return { kind: "invalid", code: "ack_binding_mismatch" };
  }

  const batchSize = options.batchSize ?? DEFAULT_ACK_BATCH_SIZE;
  if (!Number.isSafeInteger(batchSize) || batchSize < 1 || batchSize > MAX_ACK_BATCH_SIZE) {
    return { kind: "invalid", code: "ack_apply_failed" };
  }

  const securityOptions: CdcAckSecurityOptions = {
    ...(options.platform !== undefined ? { platform: options.platform } : {}),
    ...(options.uid !== undefined ? { uid: options.uid } : {}),
  };

  let dirStat: CdcAckFileStat;
  try {
    dirStat = lstatSync(ackDir);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      return { kind: "absent", fingerprint: "dir:absent" };
    }
    return { kind: "invalid", code: "ack_unreadable" };
  }

  const dirPart = statPart(dirStat);
  const workspaceKey = options.selection.workspaceKey;
  const ackPath = path.join(ackDir, `${workspaceKey}.ack`);
  const keyPath = path.join(ackDir, `${workspaceKey}.key`);
  const bindingPath = path.join(ackDir, `${workspaceKey}.binding`);

  try {
    validateAckDirSecurity(dirStat, securityOptions);
  } catch (error) {
    return {
      kind: "invalid",
      code: error instanceof CdcAckError ? error.code : "ack_unsafe_permissions",
      fingerprint: `${dirPart}|${optionalStatPart(keyPath)}|${optionalStatPart(bindingPath)}|${optionalStatPart(ackPath)}`,
    };
  }

  let ackLstat: CdcAckFileStat;
  try {
    ackLstat = lstatSync(ackPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      return { kind: "absent", fingerprint: `${dirPart}|ack:absent` };
    }
    return { kind: "invalid", code: "ack_unreadable" };
  }

  const fallbackFingerprint = `${dirPart}|${optionalStatPart(keyPath)}|${optionalStatPart(bindingPath)}|${statPart(ackLstat)}`;

  let keyBytes: Buffer | undefined;
  let binding: CdcAckBinding;
  let receipt: CdcAckReceipt;
  let fingerprint = fallbackFingerprint;
  try {
    const keyFile = readPrivateFile(keyPath, dirStat, ACK_KEY_BYTES, "ack_invalid_key", securityOptions);
    keyBytes = keyFile.bytes;
    if (keyBytes.byteLength !== ACK_KEY_BYTES) {
      throw new CdcAckError("ack_invalid_key");
    }

    const bindingFile = readPrivateFile(bindingPath, dirStat, MAX_BINDING_BYTES, "ack_invalid_binding", securityOptions);
    binding = parseAckBindingBytes(bindingFile.bytes);
    if (binding.generation !== options.selection.generation) {
      throw new CdcAckError("ack_binding_mismatch");
    }

    const ackFile = readPrivateFile(ackPath, dirStat, MAX_ACK_BYTES, "ack_invalid_format", securityOptions);
    fingerprint = `${dirPart}|${statPart(keyFile.stat)}|${statPart(bindingFile.stat)}|${statPart(ackFile.stat)}`;
    receipt = verifyAndParseAckBytes(ackFile.bytes, keyBytes, {
      workspaceKey,
      generation: options.selection.generation,
      targetWid: binding.targetWid,
    });
  } catch (error) {
    return {
      kind: "invalid",
      code: error instanceof CdcAckError ? error.code : "ack_unreadable",
      fingerprint,
    };
  } finally {
    keyBytes?.fill(0);
  }

  const applyPair = options.acknowledgePair ?? acknowledgeCapturePair;
  const coreWatermark: CdcWatermark = {
    source: "core",
    workspace_key: receipt.workspaceKey,
    generation: receipt.generation,
    schema_version: receipt.coreSchema,
    seq: receipt.coreSeq,
  };
  const runtimeWatermark: CdcWatermark = {
    source: "runtime",
    workspace_key: receipt.workspaceKey,
    generation: receipt.generation,
    schema_version: receipt.runtimeSchema,
    seq: receipt.runtimeSeq,
  };

  try {
    const progress = applyPair(
      options.dbs,
      { core: coreWatermark, runtime: runtimeWatermark },
      { maxEventsPerDb: batchSize },
    );
    return { kind: "applied", fingerprint, progress };
  } catch (error) {
    const retryable = !(error instanceof CdcCaptureError);
    return { kind: "invalid", code: "ack_apply_failed", fingerprint, retryable };
  }
}
