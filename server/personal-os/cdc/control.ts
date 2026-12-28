import { createHash } from "node:crypto";
import { closeSync, constants as fsConstants, fstatSync, lstatSync, openSync, readFileSync } from "node:fs";
import path from "node:path";
import type { DatabaseSync } from "node:sqlite";
import {
  CDC_ACK_DIR_ENV,
  consumeWorkspaceAck,
  probeWorkspaceAckFingerprint,
  type CdcAckErrorCode,
} from "./ack.ts";
import * as captureModule from "./capture.ts";
import type { CdcAckOptions, CdcAckProgress } from "./capture.ts";
import { assertCdcSelection, type CdcDatabases, type CdcSelection, type CdcWatermark } from "./types.ts";

export { CDC_ACK_DIR_ENV };
export const CDC_CONFIG_ENV = "NEX_CORE_CDC_CONFIG";

const MAX_CONFIG_BYTES = 1024 * 1024;
const MAX_CONFIG_WORKSPACES = 10_000;
const DEFAULT_REFRESH_INTERVAL_MS = 10_000;
const HEX_64_RE = /^[0-9a-f]{64}$/;
const JSON_NUM_RE = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;
const utf8Decoder = new TextDecoder("utf-8", { fatal: true });

export type CdcMode = "capture" | "paused";

export type CdcControlErrorCode =
  | "invalid_config_path"
  | "config_unreadable"
  | "config_unsafe_permissions"
  | "config_invalid_format"
  | "config_duplicate_workspace"
  | "workspace_identity_invalid"
  | "workspace_deleted"
  | "capture_operation_failed"
  | CdcAckErrorCode;

export class CdcControlError extends Error {
  readonly code: CdcControlErrorCode;
  constructor(code: CdcControlErrorCode) {
    super(`CDC control error: ${code}`);
    this.name = "CdcControlError";
    this.code = code;
  }
}

export interface CdcWorkspaceConfig extends CdcSelection {
  mode: CdcMode;
}

export interface CdcConfig {
  version: 1;
  workspaces: ReadonlyMap<string, CdcWorkspaceConfig>;
}

export type CdcConfigLoadResult =
  | { kind: "disabled" }
  | { kind: "absent"; fingerprint: string }
  | { kind: "invalid"; code: CdcControlErrorCode; fingerprint?: string }
  | { kind: "valid"; config: CdcConfig; fingerprint: string };

export interface CdcCaptureAdapter {
  enableCapture(dbs: CdcDatabases, selection: CdcSelection): void;
  pauseCapture(dbs: CdcDatabases, selection: CdcSelection): void;
  readCapture(dbs: CdcDatabases, selection: CdcSelection): { core: CdcWatermark; runtime: CdcWatermark };
  pauseIfInstalled?(dbs: CdcDatabases): void;
  acknowledgeCapturePair?(
    dbs: CdcDatabases,
    watermarks: { core: CdcWatermark; runtime: CdcWatermark },
    options?: CdcAckOptions,
  ): CdcAckProgress;
}

export interface CdcWorkspaceEntry {
  readonly id: string;
  readonly isRoot: boolean;
  readonly expectedKey?: string;
  readonly dbs: CdcDatabases;
  readonly isEligible: () => boolean;
}

export interface CdcFileStat {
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

export interface CdcControllerOptions {
  issuer: string;
  listWorkspaces: () => readonly CdcWorkspaceEntry[];
  isSubjectDeleted: (subject: string) => boolean;
  configPath?: string;
  ackDir?: string;
  ackBatchSize?: number;
  refreshIntervalMs?: number;
  capture?: CdcCaptureAdapter;
  log?: (level: "warn" | "error", code: CdcControlErrorCode) => void;
  onRefresh?: () => void;
  platform?: NodeJS.Platform;
  uid?: number;
}

export interface CdcController {
  readonly enabled: boolean;
  start(): void;
  refresh(options?: { force?: boolean }): CdcConfigLoadResult;
  reconcileWorkspace(entry: CdcWorkspaceEntry): void;
  pauseWorkspace(dbs: CdcDatabases): void;
  markFenced(coreDb: DatabaseSync): void;
  getAuthorizedCapture(workspaceKey: string): CdcSelection | undefined;
  readWorkspaceCapture(entry: CdcWorkspaceEntry): { core: CdcWatermark; runtime: CdcWatermark } | undefined;
  close(): void;
}

type VerifiedIdentity =
  | { ok: true; workspaceKey: string; subject: string }
  | { ok: false; code: "workspace_identity_invalid"; mismatched: boolean };

interface AppliedState {
  state: "capture" | "paused" | "unselected";
  workspaceKey?: string;
  generation?: string;
  maxEvents?: number;
}

interface AckCacheEntry {
  fingerprint: string;
  status: "done" | "pending" | "absent" | "invalid";
  workspaceKey: string;
  generation: string;
}

const defaultCapture: CdcCaptureAdapter = captureModule;

export function deriveWorkspaceKey(issuer: string, subject: string): string {
  if (typeof issuer !== "string" || issuer.length === 0 || typeof subject !== "string" || subject.length === 0) {
    throw new CdcControlError("workspace_identity_invalid");
  }
  return createHash("sha256").update(JSON.stringify([issuer, subject]), "utf8").digest("hex");
}

function parseStrictJson(text: string): unknown {
  const len = text.length;
  let i = 0;

  function skipWs(): void {
    while (i < len) {
      const c = text.charCodeAt(i);
      if (c === 0x20 || c === 0x09 || c === 0x0a || c === 0x0d) i++;
      else break;
    }
  }

  function parseString(): string {
    if (text.charCodeAt(i) !== 0x22) throw new CdcControlError("config_invalid_format");
    i++;
    let out = "";
    while (i < len) {
      const c = text.charCodeAt(i);
      if (c === 0x22) {
        i++;
        return out;
      }
      if (c < 0x20) throw new CdcControlError("config_invalid_format");
      if (c === 0x5c) {
        i++;
        if (i >= len) throw new CdcControlError("config_invalid_format");
        const esc = text[i++];
        switch (esc) {
          case '"':
          case "\\":
          case "/":
            out += esc;
            break;
          case "b":
            out += "\b";
            break;
          case "f":
            out += "\f";
            break;
          case "n":
            out += "\n";
            break;
          case "r":
            out += "\r";
            break;
          case "t":
            out += "\t";
            break;
          case "u": {
            const hex = text.slice(i, i + 4);
            if (!/^[0-9a-fA-F]{4}$/.test(hex)) throw new CdcControlError("config_invalid_format");
            out += String.fromCharCode(parseInt(hex, 16));
            i += 4;
            break;
          }
          default:
            throw new CdcControlError("config_invalid_format");
        }
      } else {
        out += text[i++];
      }
    }
    throw new CdcControlError("config_invalid_format");
  }

  function parseNumber(): number {
    JSON_NUM_RE.lastIndex = i;
    const match = JSON_NUM_RE.exec(text);
    if (!match) throw new CdcControlError("config_invalid_format");
    i = JSON_NUM_RE.lastIndex;
    return Number(match[0]);
  }

  function parseArray(depth: number): unknown[] {
    if (depth > 8) throw new CdcControlError("config_invalid_format");
    i++;
    skipWs();
    const arr: unknown[] = [];
    if (i < len && text.charCodeAt(i) === 0x5d) {
      i++;
      return arr;
    }
    while (true) {
      arr.push(parseValue(depth + 1));
      skipWs();
      if (i < len && text.charCodeAt(i) === 0x5d) {
        i++;
        return arr;
      }
      if (i >= len || text.charCodeAt(i) !== 0x2c) throw new CdcControlError("config_invalid_format");
      i++;
      skipWs();
    }
  }

  function parseObject(depth: number): Record<string, unknown> {
    if (depth > 8) throw new CdcControlError("config_invalid_format");
    i++;
    skipWs();
    const obj = Object.create(null) as Record<string, unknown>;
    if (i < len && text.charCodeAt(i) === 0x7d) {
      i++;
      return obj;
    }
    while (true) {
      if (i >= len || text.charCodeAt(i) !== 0x22) throw new CdcControlError("config_invalid_format");
      const key = parseString();
      if (Object.prototype.hasOwnProperty.call(obj, key)) {
        throw new CdcControlError("config_invalid_format");
      }
      skipWs();
      if (i >= len || text.charCodeAt(i) !== 0x3a) throw new CdcControlError("config_invalid_format");
      i++;
      skipWs();
      obj[key] = parseValue(depth + 1);
      skipWs();
      if (i < len && text.charCodeAt(i) === 0x7d) {
        i++;
        return obj;
      }
      if (i >= len || text.charCodeAt(i) !== 0x2c) throw new CdcControlError("config_invalid_format");
      i++;
      skipWs();
    }
  }

  function parseValue(depth: number): unknown {
    skipWs();
    if (i >= len) throw new CdcControlError("config_invalid_format");
    const ch = text[i];
    if (ch === "{") return parseObject(depth);
    if (ch === "[") return parseArray(depth);
    if (ch === '"') return parseString();
    if (ch === "t" && text.startsWith("true", i)) {
      i += 4;
      return true;
    }
    if (ch === "f" && text.startsWith("false", i)) {
      i += 5;
      return false;
    }
    if (ch === "n" && text.startsWith("null", i)) {
      i += 4;
      return null;
    }
    return parseNumber();
  }

  const root = parseValue(0);
  skipWs();
  if (i !== len) throw new CdcControlError("config_invalid_format");
  return root;
}

export function parseCdcConfigJson(text: string): CdcConfig {
  const parsed = parseStrictJson(text);
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new CdcControlError("config_invalid_format");
  }
  const obj = parsed as Record<string, unknown>;
  const topKeys = Object.keys(obj);
  if (topKeys.length !== 2 || !("version" in obj) || !("workspaces" in obj)) {
    throw new CdcControlError("config_invalid_format");
  }
  if (obj.version !== 1 || !Array.isArray(obj.workspaces) || obj.workspaces.length > MAX_CONFIG_WORKSPACES) {
    throw new CdcControlError("config_invalid_format");
  }

  const workspaces = new Map<string, CdcWorkspaceConfig>();
  for (const item of obj.workspaces) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      throw new CdcControlError("config_invalid_format");
    }
    const entry = item as Record<string, unknown>;
    const keys = Object.keys(entry);
    if (
      keys.length !== 4
      || !("workspaceKey" in entry)
      || !("generation" in entry)
      || !("maxEvents" in entry)
      || !("mode" in entry)
    ) {
      throw new CdcControlError("config_invalid_format");
    }
    const workspaceKey = entry.workspaceKey;
    const generation = entry.generation;
    const maxEvents = entry.maxEvents;
    const mode = entry.mode;
    if (
      typeof workspaceKey !== "string"
      || typeof generation !== "string"
      || typeof maxEvents !== "number"
      || (mode !== "capture" && mode !== "paused")
    ) {
      throw new CdcControlError("config_invalid_format");
    }
    const selection: CdcSelection = { workspaceKey, generation, maxEvents };
    try {
      assertCdcSelection(selection);
    } catch {
      throw new CdcControlError("config_invalid_format");
    }
    if (workspaces.has(workspaceKey)) {
      throw new CdcControlError("config_duplicate_workspace");
    }
    workspaces.set(workspaceKey, { ...selection, mode });
  }

  return { version: 1, workspaces };
}

export function validateConfigFileSecurity(
  fileStat: CdcFileStat,
  dirStat: CdcFileStat,
  options?: { platform?: NodeJS.Platform; uid?: number },
): void {
  if (fileStat.isSymbolicLink() || !fileStat.isFile() || fileStat.size > MAX_CONFIG_BYTES) {
    throw new CdcControlError("config_unsafe_permissions");
  }
  if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) {
    throw new CdcControlError("config_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  if (platform !== "win32") {
    const uid = options?.uid ?? (typeof process.getuid === "function" ? process.getuid() : undefined);
    if (uid !== undefined && fileStat.uid !== uid && fileStat.uid !== 0) {
      throw new CdcControlError("config_unsafe_permissions");
    }
    if (uid !== undefined && dirStat.uid !== uid && dirStat.uid !== 0) {
      throw new CdcControlError("config_unsafe_permissions");
    }
    if ((fileStat.mode & 0o077) !== 0 || (dirStat.mode & 0o077) !== 0) {
      throw new CdcControlError("config_unsafe_permissions");
    }
  }
}

function statFingerprint(fileStat: CdcFileStat, dirStat: CdcFileStat): string {
  return `${fileStat.dev}:${fileStat.ino}:${fileStat.size}:${fileStat.mtimeMs}:${fileStat.ctimeMs}:${fileStat.mode}:${fileStat.uid}|${dirStat.dev}:${dirStat.ino}:${dirStat.mode}:${dirStat.uid}`;
}

function probeConfigFingerprint(configPath: string): { kind: "absent"; fingerprint: string } | { kind: "present"; fingerprint: string } | { kind: "error" } {
  let fileStat: CdcFileStat;
  try {
    fileStat = lstatSync(configPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      return { kind: "absent", fingerprint: "absent" };
    }
    return { kind: "error" };
  }
  try {
    const dirStat = lstatSync(path.dirname(configPath));
    return { kind: "present", fingerprint: statFingerprint(fileStat, dirStat) };
  } catch {
    return { kind: "error" };
  }
}

export function loadCdcConfigFile(
  rawConfigPath: string | undefined,
  options?: { platform?: NodeJS.Platform; uid?: number },
): CdcConfigLoadResult {
  if (rawConfigPath === undefined || rawConfigPath.trim() === "") {
    return { kind: "disabled" };
  }
  const configPath = rawConfigPath.trim();
  if (configPath.includes("\0") || !path.isAbsolute(configPath)) {
    return { kind: "invalid", code: "invalid_config_path" };
  }

  let lstat: CdcFileStat;
  try {
    lstat = lstatSync(configPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      return { kind: "absent", fingerprint: "absent" };
    }
    return { kind: "invalid", code: "config_unreadable" };
  }

  let dirStat: CdcFileStat;
  try {
    dirStat = lstatSync(path.dirname(configPath));
  } catch {
    return { kind: "invalid", code: "config_unreadable" };
  }

  const fingerprint = statFingerprint(lstat, dirStat);
  try {
    validateConfigFileSecurity(lstat, dirStat, options);
  } catch (error) {
    return {
      kind: "invalid",
      code: error instanceof CdcControlError ? error.code : "config_unsafe_permissions",
      fingerprint,
    };
  }

  const platform = options?.platform ?? process.platform;
  const noFollow = platform !== "win32" && typeof fsConstants.O_NOFOLLOW === "number" ? fsConstants.O_NOFOLLOW : 0;
  let fd: number | undefined;
  let rawBytes: Buffer;
  try {
    fd = openSync(configPath, fsConstants.O_RDONLY | noFollow);
    const fdStat = fstatSync(fd);
    validateConfigFileSecurity(fdStat, dirStat, options);
    if (platform !== "win32" && (fdStat.dev !== lstat.dev || fdStat.ino !== lstat.ino)) {
      return { kind: "invalid", code: "config_unsafe_permissions", fingerprint };
    }
    rawBytes = readFileSync(fd);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      return { kind: "absent", fingerprint: "absent" };
    }
    if (error instanceof CdcControlError) {
      return { kind: "invalid", code: error.code, fingerprint };
    }
    const errCode = (error as NodeJS.ErrnoException)?.code;
    return {
      kind: "invalid",
      code: errCode === "ELOOP" ? "config_unsafe_permissions" : "config_unreadable",
      fingerprint,
    };
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore close error on read-only fd
      }
    }
  }

  if (rawBytes.byteLength > MAX_CONFIG_BYTES) {
    return { kind: "invalid", code: "config_unsafe_permissions", fingerprint };
  }

  let text: string;
  try {
    text = utf8Decoder.decode(rawBytes);
  } catch {
    return { kind: "invalid", code: "config_invalid_format", fingerprint };
  }

  try {
    const config = parseCdcConfigJson(text);
    return { kind: "valid", config, fingerprint };
  } catch (error) {
    return {
      kind: "invalid",
      code: error instanceof CdcControlError ? error.code : "config_invalid_format",
      fingerprint,
    };
  }
}

export function verifyWorkspaceIdentity(
  coreDb: DatabaseSync,
  expectedIssuer: string,
  expectedWorkspaceKey?: string,
): VerifiedIdentity {
  if (!expectedIssuer) {
    return { ok: false, code: "workspace_identity_invalid", mismatched: true };
  }
  if (expectedWorkspaceKey !== undefined && !HEX_64_RE.test(expectedWorkspaceKey)) {
    return { ok: false, code: "workspace_identity_invalid", mismatched: true };
  }
  try {
    const provider = coreDb
      .prepare("SELECT base_url, connected, external_identity_id FROM identity_provider WHERE id=1")
      .get() as { base_url?: unknown; connected?: unknown; external_identity_id?: unknown } | undefined;
    if (!provider || typeof provider.base_url !== "string" || provider.base_url !== expectedIssuer) {
      return { ok: false, code: "workspace_identity_invalid", mismatched: Boolean(provider?.base_url) };
    }
    if (provider.connected !== 1 || typeof provider.external_identity_id !== "string" || provider.external_identity_id.length === 0) {
      return { ok: false, code: "workspace_identity_invalid", mismatched: false };
    }
    const linked = coreDb
      .prepare("SELECT id, issuer, subject, status FROM external_identities WHERE id=? AND status='active'")
      .get(provider.external_identity_id) as { id?: unknown; issuer?: unknown; subject?: unknown; status?: unknown } | undefined;
    if (
      !linked
      || typeof linked.issuer !== "string"
      || linked.issuer !== expectedIssuer
      || typeof linked.subject !== "string"
      || linked.subject.length === 0
    ) {
      return { ok: false, code: "workspace_identity_invalid", mismatched: true };
    }
    const activeRows = coreDb
      .prepare("SELECT DISTINCT issuer, subject FROM external_identities WHERE status='active'")
      .all() as Array<{ issuer?: unknown; subject?: unknown }>;
    if (
      activeRows.length !== 1
      || activeRows[0]?.issuer !== expectedIssuer
      || activeRows[0]?.subject !== linked.subject
    ) {
      return { ok: false, code: "workspace_identity_invalid", mismatched: true };
    }
    const derivedKey = deriveWorkspaceKey(expectedIssuer, linked.subject);
    if (expectedWorkspaceKey !== undefined && derivedKey !== expectedWorkspaceKey) {
      return { ok: false, code: "workspace_identity_invalid", mismatched: true };
    }
    return { ok: true, workspaceKey: derivedKey, subject: linked.subject };
  } catch {
    return { ok: false, code: "workspace_identity_invalid", mismatched: true };
  }
}

function hasMetaTable(db: DatabaseSync): boolean {
  return Boolean(db.prepare("SELECT 1 FROM main.sqlite_master WHERE type='table' AND name='__nex_cdc_meta'").get());
}

function hasCdcTriggers(db: DatabaseSync): boolean {
  return Boolean(db.prepare("SELECT 1 FROM main.sqlite_master WHERE type='trigger' AND name GLOB '__nex_cdc_*' LIMIT 1").get());
}

interface MetaRow {
  workspace_key?: unknown;
  generation?: unknown;
  max_events?: unknown;
  state?: unknown;
}

function readMetaRow(db: DatabaseSync): MetaRow | undefined {
  return db
    .prepare("SELECT workspace_key, generation, max_events, state FROM __nex_cdc_meta WHERE id=1")
    .get() as MetaRow | undefined;
}

function selectionFromMetaRow(row: MetaRow | undefined): CdcSelection | undefined {
  if (
    !row
    || typeof row.workspace_key !== "string"
    || typeof row.generation !== "string"
    || typeof row.max_events !== "number"
  ) {
    return undefined;
  }
  const selection: CdcSelection = {
    workspaceKey: row.workspace_key,
    generation: row.generation,
    maxEvents: row.max_events,
  };
  try {
    assertCdcSelection(selection);
    return selection;
  } catch {
    return undefined;
  }
}

export function pauseIfInstalled(dbs: CdcDatabases, capture: CdcCaptureAdapter = defaultCapture): void {
  if (typeof capture.pauseIfInstalled === "function") {
    capture.pauseIfInstalled(dbs);
    return;
  }
  const coreInstalled = hasMetaTable(dbs.core);
  const runtimeInstalled = hasMetaTable(dbs.runtime);
  if (!coreInstalled && !runtimeInstalled) {
    return;
  }
  const coreRow = coreInstalled ? readMetaRow(dbs.core) : undefined;
  const runtimeRow = runtimeInstalled ? readMetaRow(dbs.runtime) : undefined;
  if (
    coreInstalled
    && runtimeInstalled
    && coreRow?.state === "paused"
    && runtimeRow?.state === "paused"
    && !hasCdcTriggers(dbs.core)
    && !hasCdcTriggers(dbs.runtime)
  ) {
    return;
  }
  const coreSelection = selectionFromMetaRow(coreRow);
  const runtimeSelection = selectionFromMetaRow(runtimeRow);
  if (
    coreSelection
    && runtimeSelection
    && (
      coreSelection.workspaceKey !== runtimeSelection.workspaceKey
      || coreSelection.generation !== runtimeSelection.generation
      || coreSelection.maxEvents !== runtimeSelection.maxEvents
    )
  ) {
    throw new CdcControlError("capture_operation_failed");
  }
  const selection = coreSelection ?? runtimeSelection;
  if (!selection) {
    throw new CdcControlError("capture_operation_failed");
  }
  capture.pauseCapture(dbs, selection);
}

function defaultLog(level: "warn" | "error", code: CdcControlErrorCode): void {
  if (level === "error") console.error("[cdc-control]", code);
  else console.warn("[cdc-control]", code);
}

export function createCdcController(options: CdcControllerOptions): CdcController {
  const rawConfigPath = options.configPath !== undefined ? options.configPath : process.env[CDC_CONFIG_ENV];
  const configured = rawConfigPath !== undefined && rawConfigPath.trim() !== "";
  const rawAckDir = options.ackDir !== undefined ? options.ackDir : process.env[CDC_ACK_DIR_ENV];
  const ackConfigured = rawAckDir !== undefined && rawAckDir.trim() !== "";
  const capture = options.capture ?? defaultCapture;
  const log = options.log ?? defaultLog;
  const refreshIntervalMs = options.refreshIntervalMs ?? DEFAULT_REFRESH_INTERVAL_MS;
  const securityOptions = {
    ...(options.platform !== undefined ? { platform: options.platform } : {}),
    ...(options.uid !== undefined ? { uid: options.uid } : {}),
  };

  let closed = false;
  let reconciling = false;
  let timer: ReturnType<typeof setInterval> | undefined;
  let lastResult: CdcConfigLoadResult = configured ? { kind: "absent", fingerprint: "" } : { kind: "disabled" };
  let lastFingerprint: string | undefined;
  let lastLoggedInvalidKey: string | undefined;
  let lastLoggedAckDirError: string | undefined;
  const applied = new WeakMap<DatabaseSync, AppliedState>();
  const ackCache = new WeakMap<DatabaseSync, AckCacheEntry>();
  const lastLoggedAckError = new WeakMap<DatabaseSync, string>();
  const fencedDbs = new WeakSet<DatabaseSync>();

  function safePauseIfInstalled(dbs: CdcDatabases): void {
    if (fencedDbs.has(dbs.core)) return;
    ackCache.delete(dbs.core);
    lastLoggedAckError.delete(dbs.core);
    const prev = applied.get(dbs.core);
    if (prev?.state === "unselected") return;
    try {
      pauseIfInstalled(dbs, capture);
      applied.set(dbs.core, { state: "unselected" });
    } catch {
      log("error", "capture_operation_failed");
    }
  }

  function applyEntry(
    entry: CdcWorkspaceEntry,
    verified: VerifiedIdentity | undefined,
    duplicateKeys: ReadonlySet<string>,
    configResult: CdcConfigLoadResult,
  ): void {
    if (closed || fencedDbs.has(entry.dbs.core)) return;
    if (!entry.isEligible()) {
      safePauseIfInstalled(entry.dbs);
      return;
    }
    if (!verified || !verified.ok) {
      if (verified?.mismatched) log("warn", "workspace_identity_invalid");
      safePauseIfInstalled(entry.dbs);
      return;
    }
    if (duplicateKeys.has(verified.workspaceKey)) {
      log("error", "config_duplicate_workspace");
      safePauseIfInstalled(entry.dbs);
      return;
    }
    let deleted = false;
    try {
      deleted = options.isSubjectDeleted(verified.subject);
    } catch {
      deleted = true;
    }
    if (deleted) {
      safePauseIfInstalled(entry.dbs);
      return;
    }
    if (configResult.kind !== "valid") {
      safePauseIfInstalled(entry.dbs);
      return;
    }
    const spec = configResult.config.workspaces.get(verified.workspaceKey);
    if (!spec) {
      safePauseIfInstalled(entry.dbs);
      return;
    }
    const selection: CdcSelection = {
      workspaceKey: spec.workspaceKey,
      generation: spec.generation,
      maxEvents: spec.maxEvents,
    };
    const prev = applied.get(entry.dbs.core);
    if (
      prev
      && prev.state === spec.mode
      && prev.workspaceKey === spec.workspaceKey
      && prev.generation === spec.generation
      && prev.maxEvents === spec.maxEvents
    ) {
      return;
    }

    if (spec.mode === "capture") {
      try {
        capture.enableCapture(entry.dbs, selection);
        const watermarks = capture.readCapture(entry.dbs, selection);
        if (
          watermarks.core.workspace_key !== spec.workspaceKey
          || watermarks.runtime.workspace_key !== spec.workspaceKey
          || watermarks.core.generation !== spec.generation
          || watermarks.runtime.generation !== spec.generation
        ) {
          throw new CdcControlError("capture_operation_failed");
        }
        applied.set(entry.dbs.core, {
          state: "capture",
          workspaceKey: spec.workspaceKey,
          generation: spec.generation,
          maxEvents: spec.maxEvents,
        });
        ackCache.delete(entry.dbs.core);
        lastLoggedAckError.delete(entry.dbs.core);
      } catch {
        log("error", "capture_operation_failed");
        applied.delete(entry.dbs.core);
        ackCache.delete(entry.dbs.core);
        lastLoggedAckError.delete(entry.dbs.core);
        try {
          pauseIfInstalled(entry.dbs, capture);
          applied.set(entry.dbs.core, { state: "unselected" });
        } catch {
          // keep legacy business running without throwing
        }
      }
      return;
    }

    try {
      capture.pauseCapture(entry.dbs, selection);
      applied.set(entry.dbs.core, {
        state: "paused",
        workspaceKey: spec.workspaceKey,
        generation: spec.generation,
        maxEvents: spec.maxEvents,
      });
      ackCache.delete(entry.dbs.core);
      lastLoggedAckError.delete(entry.dbs.core);
    } catch {
      log("error", "capture_operation_failed");
      applied.delete(entry.dbs.core);
      safePauseIfInstalled(entry.dbs);
    }
  }

  function verifyAll(entries: readonly CdcWorkspaceEntry[]): {
    verifiedByEntry: Map<CdcWorkspaceEntry, VerifiedIdentity>;
    duplicateKeys: Set<string>;
  } {
    const verifiedByEntry = new Map<CdcWorkspaceEntry, VerifiedIdentity>();
    const seenKeys = new Set<string>();
    const duplicateKeys = new Set<string>();
    for (const entry of entries) {
      if (!entry.isEligible()) continue;
      const result = verifyWorkspaceIdentity(entry.dbs.core, options.issuer, entry.isRoot ? undefined : entry.expectedKey);
      verifiedByEntry.set(entry, result);
      if (result.ok) {
        if (seenKeys.has(result.workspaceKey)) duplicateKeys.add(result.workspaceKey);
        else seenKeys.add(result.workspaceKey);
      }
    }
    return { verifiedByEntry, duplicateKeys };
  }

  function reconcileAll(configResult: CdcConfigLoadResult): void {
    if (closed || reconciling) return;
    reconciling = true;
    try {
      const entries = options.listWorkspaces();
      if (configResult.kind !== "valid") {
        for (const entry of entries) safePauseIfInstalled(entry.dbs);
        return;
      }
      const { verifiedByEntry, duplicateKeys } = verifyAll(entries);
      for (const entry of entries) {
        if (closed) break;
        applyEntry(entry, verifiedByEntry.get(entry), duplicateKeys, configResult);
      }
    } catch {
      log("error", "capture_operation_failed");
    } finally {
      reconciling = false;
    }
  }

  function consumeAcks(force: boolean): void {
    if (closed || !configured || !ackConfigured || lastResult.kind !== "valid" || reconciling) return;
    const trimmedAckDir = rawAckDir.trim();
    if (!path.isAbsolute(trimmedAckDir) || trimmedAckDir.includes("\0")) {
      if (lastLoggedAckDirError !== "invalid_ack_dir") {
        lastLoggedAckDirError = "invalid_ack_dir";
        log("warn", "invalid_ack_dir");
      }
      return;
    }
    lastLoggedAckDirError = undefined;

    const entries = options.listWorkspaces();
    const dueEntries: CdcWorkspaceEntry[] = [];
    for (const entry of entries) {
      if (closed) return;
      if (fencedDbs.has(entry.dbs.core)) continue;
      const prev = applied.get(entry.dbs.core);
      if (!prev || prev.state !== "capture" || !prev.workspaceKey || !prev.generation) continue;
      const probe = probeWorkspaceAckFingerprint(trimmedAckDir, prev.workspaceKey);
      if (probe.kind === "absent") {
        ackCache.set(entry.dbs.core, {
          fingerprint: probe.fingerprint,
          status: "absent",
          workspaceKey: prev.workspaceKey,
          generation: prev.generation,
        });
        lastLoggedAckError.delete(entry.dbs.core);
        continue;
      }
      if (!force && probe.kind === "present") {
        const cached = ackCache.get(entry.dbs.core);
        if (
          cached
          && cached.fingerprint === probe.fingerprint
          && cached.workspaceKey === prev.workspaceKey
          && cached.generation === prev.generation
          && (cached.status === "done" || cached.status === "invalid")
        ) {
          continue;
        }
      }
      dueEntries.push(entry);
    }

    if (dueEntries.length === 0) return;

    reconciling = true;
    try {
      const { verifiedByEntry, duplicateKeys } = verifyAll(entries);
      for (const entry of dueEntries) {
        if (closed) break;
        const verified = verifiedByEntry.get(entry);
        let deleted = false;
        if (verified?.ok) {
          try {
            deleted = options.isSubjectDeleted(verified.subject);
          } catch {
            deleted = true;
          }
        }
        const spec = verified?.ok ? lastResult.config.workspaces.get(verified.workspaceKey) : undefined;
        if (
          !entry.isEligible()
          || !verified?.ok
          || duplicateKeys.has(verified.workspaceKey)
          || deleted
          || !spec
          || spec.mode !== "capture"
        ) {
          ackCache.delete(entry.dbs.core);
          lastLoggedAckError.delete(entry.dbs.core);
          applyEntry(entry, verified, duplicateKeys, lastResult);
          continue;
        }

        const ackResult = consumeWorkspaceAck({
          ackDir: trimmedAckDir,
          dbs: entry.dbs,
          selection: {
            workspaceKey: spec.workspaceKey,
            generation: spec.generation,
            maxEvents: spec.maxEvents,
          },
          ...(options.ackBatchSize !== undefined ? { batchSize: options.ackBatchSize } : {}),
          ...(capture.acknowledgeCapturePair !== undefined ? { acknowledgePair: capture.acknowledgeCapturePair } : {}),
          ...securityOptions,
        });

        if (ackResult.kind === "applied") {
          ackCache.set(entry.dbs.core, {
            fingerprint: ackResult.fingerprint,
            status: ackResult.progress.done ? "done" : "pending",
            workspaceKey: spec.workspaceKey,
            generation: spec.generation,
          });
          lastLoggedAckError.delete(entry.dbs.core);
        } else if (ackResult.kind === "absent") {
          ackCache.set(entry.dbs.core, {
            fingerprint: ackResult.fingerprint,
            status: "absent",
            workspaceKey: spec.workspaceKey,
            generation: spec.generation,
          });
          lastLoggedAckError.delete(entry.dbs.core);
        } else if (ackResult.kind === "invalid") {
          const errKey = `${ackResult.code}:${ackResult.fingerprint ?? ""}`;
          if (lastLoggedAckError.get(entry.dbs.core) !== errKey) {
            lastLoggedAckError.set(entry.dbs.core, errKey);
            log(ackResult.code === "ack_apply_failed" ? "error" : "warn", ackResult.code);
          }
          if (!ackResult.retryable && ackResult.fingerprint !== undefined) {
            ackCache.set(entry.dbs.core, {
              fingerprint: ackResult.fingerprint,
              status: "invalid",
              workspaceKey: spec.workspaceKey,
              generation: spec.generation,
            });
          } else {
            ackCache.delete(entry.dbs.core);
          }
        }
      }
    } catch {
      log("error", "ack_apply_failed");
    } finally {
      reconciling = false;
    }
  }

  function refresh(refreshOptions?: { force?: boolean }): CdcConfigLoadResult {
    if (closed || !configured) return lastResult;
    const trimmedPath = rawConfigPath.trim();
    if (!refreshOptions?.force && lastFingerprint !== undefined && path.isAbsolute(trimmedPath) && !trimmedPath.includes("\0")) {
      const probe = probeConfigFingerprint(trimmedPath);
      if (probe.kind !== "error" && probe.fingerprint === lastFingerprint) {
        if (lastResult.kind === "valid") {
          consumeAcks(false);
          if (!closed) options.onRefresh?.();
        }
        return lastResult;
      }
    }
    const result = loadCdcConfigFile(rawConfigPath, securityOptions);
    lastResult = result;
    lastFingerprint = result.kind === "disabled" ? undefined : result.fingerprint;
    if (result.kind === "invalid") {
      const logKey = `${result.code}:${result.fingerprint ?? ""}`;
      if (logKey !== lastLoggedInvalidKey) {
        lastLoggedInvalidKey = logKey;
        log("warn", result.code);
      }
    } else {
      lastLoggedInvalidKey = undefined;
    }
    reconcileAll(result);
    if (result.kind === "valid") {
      consumeAcks(Boolean(refreshOptions?.force));
      if (!closed) options.onRefresh?.();
    }
    return result;
  }

  function start(): void {
    if (closed) return;
    if (!configured) {
      reconcileAll(lastResult);
      return;
    }
    refresh({ force: true });
    if (!closed && timer === undefined && refreshIntervalMs > 0) {
      timer = setInterval(() => {
        if (!closed) refresh();
      }, refreshIntervalMs);
      timer.unref();
    }
  }

  function reconcileWorkspace(entry: CdcWorkspaceEntry): void {
    if (closed || reconciling) return;
    if (!configured) {
      reconciling = true;
      try {
        safePauseIfInstalled(entry.dbs);
      } finally {
        reconciling = false;
      }
      return;
    }
    const trimmedPath = rawConfigPath.trim();
    if (path.isAbsolute(trimmedPath) && !trimmedPath.includes("\0")) {
      const probe = probeConfigFingerprint(trimmedPath);
      if (lastFingerprint === undefined || probe.kind === "error" || probe.fingerprint !== lastFingerprint) {
        refresh({ force: true });
        return;
      }
    } else if (lastFingerprint === undefined) {
      refresh({ force: true });
      return;
    }
    reconciling = true;
    try {
      const entries = options.listWorkspaces();
      const allEntries = entries.some((item) => item.dbs.core === entry.dbs.core) ? entries : [...entries, entry];
      const { verifiedByEntry, duplicateKeys } = verifyAll(allEntries);
      for (const item of allEntries) {
        const identity = verifiedByEntry.get(item);
        if (item.dbs.core === entry.dbs.core || (identity?.ok && duplicateKeys.has(identity.workspaceKey))) {
          applyEntry(item, identity, duplicateKeys, lastResult);
        }
      }
    } catch {
      log("error", "capture_operation_failed");
    } finally {
      reconciling = false;
    }
    if (lastResult.kind === "valid" && applied.get(entry.dbs.core)?.state === "capture") {
      consumeAcks(false);
      if (!closed) options.onRefresh?.();
    }
  }

  function pauseWorkspace(dbs: CdcDatabases): void {
    if (closed || fencedDbs.has(dbs.core)) return;
    ackCache.delete(dbs.core);
    lastLoggedAckError.delete(dbs.core);
    try {
      pauseIfInstalled(dbs, capture);
      applied.set(dbs.core, { state: "unselected" });
    } catch {
      log("error", "capture_operation_failed");
    }
  }

  function markFenced(coreDb: DatabaseSync): void {
    fencedDbs.add(coreDb);
    ackCache.delete(coreDb);
    lastLoggedAckError.delete(coreDb);
  }

  function getAuthorizedCapture(workspaceKey: string): CdcSelection | undefined {
    if (closed || !configured || lastResult.kind !== "valid") return undefined;
    const current = loadCdcConfigFile(rawConfigPath, securityOptions);
    if (current.kind !== "valid" || current.fingerprint !== lastResult.fingerprint) return undefined;
    const spec = current.config.workspaces.get(workspaceKey);
    if (!spec || spec.mode !== "capture") return undefined;
    return {
      workspaceKey: spec.workspaceKey,
      generation: spec.generation,
      maxEvents: spec.maxEvents,
    };
  }

  function readWorkspaceCapture(entry: CdcWorkspaceEntry): { core: CdcWatermark; runtime: CdcWatermark } | undefined {
    if (closed || !configured || lastResult.kind !== "valid" || !entry.isEligible()) return undefined;
    const verified = verifyWorkspaceIdentity(entry.dbs.core, options.issuer, entry.isRoot ? undefined : entry.expectedKey);
    if (!verified.ok) return undefined;
    try {
      if (options.isSubjectDeleted(verified.subject)) return undefined;
    } catch {
      return undefined;
    }
    const spec = lastResult.config.workspaces.get(verified.workspaceKey);
    if (!spec || spec.mode !== "capture") return undefined;
    try {
      return capture.readCapture(entry.dbs, {
        workspaceKey: spec.workspaceKey,
        generation: spec.generation,
        maxEvents: spec.maxEvents,
      });
    } catch {
      log("error", "capture_operation_failed");
      return undefined;
    }
  }

  function close(): void {
    if (closed) return;
    closed = true;
    if (timer !== undefined) {
      clearInterval(timer);
      timer = undefined;
    }
  }

  return {
    get enabled() {
      return configured;
    },
    start,
    refresh,
    reconcileWorkspace,
    pauseWorkspace,
    markFenced,
    getAuthorizedCapture,
    readWorkspaceCapture,
    close,
  };
}
