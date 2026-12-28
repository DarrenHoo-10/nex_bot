import { createHash } from "node:crypto";
import { closeSync, constants as fsConstants, existsSync, fstatSync, lstatSync, openSync, readFileSync, realpathSync } from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { verifyWorkspaceIdentity } from "./control.ts";
import { hasWorkspaceFenceMarker } from "./fence.ts";

export const CDC_ROOT_HOST_DIR_ENV = "NEX_CORE_CDC_ROOT_HOST_DIR";
export const ROOT_HOST_PIN = ".nex-root-host-pin";
export const ROOT_HOST_MANIFEST_FILENAME = ".nex-root-host-ready";
export const ROOT_HOST_MANIFEST_VERSION = "nex-root-host-v1";

const MAX_MANIFEST_BYTES = 512;
const HEX_64_RE = /^[0-9a-f]{64}$/;
const CORE_ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;

export type CdcRootHostErrorCode =
  | "invalid_root_host_dir"
  | "root_host_unsafe_permissions"
  | "root_host_not_ready"
  | "root_host_invalid_manifest"
  | "root_host_db_missing"
  | "root_host_identity_mismatch"
  | "root_host_not_isolated"
  | "root_host_shared_data_mismatch"
  | "root_host_shared_feishu_conflict"
  | "root_host_duplicate_workspace"
  | "root_already_fenced_requires_host";

export class CdcRootHostError extends Error {
  readonly code: CdcRootHostErrorCode;
  constructor(code: CdcRootHostErrorCode) {
    super(`CDC root host error: ${code}`);
    this.name = "CdcRootHostError";
    this.code = code;
  }
}

export interface RootHostFileStat {
  isFile(): boolean;
  isDirectory(): boolean;
  isSymbolicLink(): boolean;
  mode: number;
  uid: number;
  nlink: number;
  size: number;
  dev: number;
  ino: number;
}

export interface RootHostSecurityOptions {
  platform?: NodeJS.Platform;
  uid?: number;
}

export interface RootHostManifest {
  version: typeof ROOT_HOST_MANIFEST_VERSION;
  legacyRootKey: string;
  publicCoreId: string;
  issuerSha256: string;
  deletedSubjectsSha256: string;
  feishuRoutingSha256: string;
}

export interface DeletedSubjectRow {
  issuer: string;
  subject: string;
  deleted_at: number;
}

export interface FeishuBindingRow {
  app_id: string;
  tenant_key: string;
  open_id: string;
  issuer: string;
  subject: string;
  enabled: number;
  version: number;
}

export interface FeishuGroupClaimRow {
  app_id: string;
  tenant_key: string;
  chat_id: string;
  issuer: string;
  subject: string;
  actor_open_id: string;
  enabled: number;
}

export type DecoupledRootHostPlan =
  | { mode: "legacy" }
  | {
      mode: "decoupled";
      hostDir: string;
      legacyRootDir: string;
      legacyRootKey: string;
      legacyRootSubject: string;
      publicCoreId: string;
      issuer: string;
    };

export interface PrepareRootHostOptions extends RootHostSecurityOptions {
  legacyRootDir: string;
  hostDir?: string;
  sharedFeishuAppId?: string;
}

function sha256Utf8(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

function assertPrintableAsciiLf(bytes: Buffer): void {
  for (let i = 0; i < bytes.byteLength; i++) {
    const b = bytes[i]!;
    if (b !== 0x0a && (b < 0x20 || b > 0x7e)) {
      throw new CdcRootHostError("root_host_invalid_manifest");
    }
  }
}

export function digestDeletedSubjects(rows: readonly DeletedSubjectRow[]): string {
  const canonical = rows
    .map((r) => [r.issuer, r.subject, r.deleted_at] as const)
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : a[1] < b[1] ? -1 : a[1] > b[1] ? 1 : a[2] - b[2]));
  return sha256Utf8(JSON.stringify(canonical));
}

export function digestFeishuRouting(
  bindings: readonly FeishuBindingRow[],
  claims: readonly FeishuGroupClaimRow[],
): string {
  const sortedBindings = bindings
    .map((b) => [b.app_id, b.tenant_key, b.open_id, b.issuer, b.subject, b.enabled, b.version] as const)
    .sort((a, b) => {
      for (let i = 0; i < 3; i++) {
        if (a[i]! < b[i]!) return -1;
        if (a[i]! > b[i]!) return 1;
      }
      return 0;
    });
  const sortedClaims = claims
    .map((c) => [c.app_id, c.tenant_key, c.chat_id, c.issuer, c.subject, c.actor_open_id, c.enabled] as const)
    .sort((a, b) => {
      for (let i = 0; i < 3; i++) {
        if (a[i]! < b[i]!) return -1;
        if (a[i]! > b[i]!) return 1;
      }
      return 0;
    });
  return sha256Utf8(JSON.stringify({ bindings: sortedBindings, claims: sortedClaims }));
}

export function formatRootHostManifest(data: Omit<RootHostManifest, "version">): Buffer {
  if (
    !HEX_64_RE.test(data.legacyRootKey)
    || !CORE_ID_RE.test(data.publicCoreId)
    || !HEX_64_RE.test(data.issuerSha256)
    || !HEX_64_RE.test(data.deletedSubjectsSha256)
    || !HEX_64_RE.test(data.feishuRoutingSha256)
  ) {
    throw new CdcRootHostError("root_host_invalid_manifest");
  }
  return Buffer.from(
    `${[
      ROOT_HOST_MANIFEST_VERSION,
      data.legacyRootKey,
      data.publicCoreId,
      data.issuerSha256,
      data.deletedSubjectsSha256,
      data.feishuRoutingSha256,
    ].join(" ")}\n`,
    "ascii",
  );
}

export function parseRootHostManifestBytes(bytes: Buffer): RootHostManifest {
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_MANIFEST_BYTES) {
    throw new CdcRootHostError("root_host_invalid_manifest");
  }
  assertPrintableAsciiLf(bytes);
  const nl = bytes.indexOf(0x0a);
  if (nl <= 0 || nl !== bytes.byteLength - 1) {
    throw new CdcRootHostError("root_host_invalid_manifest");
  }
  const tokens = bytes.subarray(0, nl).toString("ascii").split(" ");
  if (tokens.length !== 6) {
    throw new CdcRootHostError("root_host_invalid_manifest");
  }
  const [version, legacyRootKey, publicCoreId, issuerSha256, deletedSubjectsSha256, feishuRoutingSha256] = tokens as [
    string,
    string,
    string,
    string,
    string,
    string,
  ];
  if (
    version !== ROOT_HOST_MANIFEST_VERSION
    || !HEX_64_RE.test(legacyRootKey)
    || !CORE_ID_RE.test(publicCoreId)
    || !HEX_64_RE.test(issuerSha256)
    || !HEX_64_RE.test(deletedSubjectsSha256)
    || !HEX_64_RE.test(feishuRoutingSha256)
  ) {
    throw new CdcRootHostError("root_host_invalid_manifest");
  }
  return {
    version: ROOT_HOST_MANIFEST_VERSION,
    legacyRootKey,
    publicCoreId,
    issuerSha256,
    deletedSubjectsSha256,
    feishuRoutingSha256,
  };
}

export function validateRootHostDirSecurity(
  dirStat: RootHostFileStat,
  options?: RootHostSecurityOptions,
): void {
  if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) {
    throw new CdcRootHostError("root_host_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  if (platform !== "win32") {
    const uid = options?.uid ?? (typeof process.getuid === "function" ? process.getuid() : undefined);
    if (uid !== undefined && dirStat.uid !== uid && dirStat.uid !== 0) {
      throw new CdcRootHostError("root_host_unsafe_permissions");
    }
    if ((dirStat.mode & 0o077) !== 0) {
      throw new CdcRootHostError("root_host_unsafe_permissions");
    }
  }
}

export function validateRootHostFileSecurity(
  fileStat: RootHostFileStat,
  dirStat: RootHostFileStat,
  maxBytes: number,
  options?: RootHostSecurityOptions,
): void {
  validateRootHostDirSecurity(dirStat, options);
  if (fileStat.isSymbolicLink() || !fileStat.isFile() || fileStat.size > maxBytes) {
    throw new CdcRootHostError("root_host_unsafe_permissions");
  }
  const platform = options?.platform ?? process.platform;
  if (platform !== "win32") {
    const uid = options?.uid ?? (typeof process.getuid === "function" ? process.getuid() : undefined);
    if (uid !== undefined && fileStat.uid !== uid && fileStat.uid !== 0) {
      throw new CdcRootHostError("root_host_unsafe_permissions");
    }
    if ((fileStat.mode & 0o077) !== 0) {
      throw new CdcRootHostError("root_host_unsafe_permissions");
    }
    if (fileStat.nlink !== 1) {
      throw new CdcRootHostError("root_host_unsafe_permissions");
    }
  }
}

function readPrivateHostFile(
  manifestPath: string,
  dirStat: RootHostFileStat,
  options?: RootHostSecurityOptions,
): Buffer {
  let lstat: RootHostFileStat;
  try {
    lstat = lstatSync(manifestPath);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") {
      throw new CdcRootHostError("root_host_not_ready");
    }
    throw new CdcRootHostError("root_host_unsafe_permissions");
  }
  validateRootHostFileSecurity(lstat, dirStat, MAX_MANIFEST_BYTES, options);

  const platform = options?.platform ?? process.platform;
  const noFollow = platform !== "win32" && typeof fsConstants.O_NOFOLLOW === "number" ? fsConstants.O_NOFOLLOW : 0;
  let fd: number | undefined;
  try {
    fd = openSync(manifestPath, fsConstants.O_RDONLY | noFollow);
    const fdStat = fstatSync(fd);
    validateRootHostFileSecurity(fdStat, dirStat, MAX_MANIFEST_BYTES, options);
    if (platform !== "win32" && (fdStat.dev !== lstat.dev || fdStat.ino !== lstat.ino)) {
      throw new CdcRootHostError("root_host_unsafe_permissions");
    }
    return readFileSync(fd);
  } catch (error) {
    if (error instanceof CdcRootHostError) throw error;
    const code = (error as NodeJS.ErrnoException)?.code;
    if (code === "ENOENT") throw new CdcRootHostError("root_host_not_ready");
    throw new CdcRootHostError("root_host_unsafe_permissions");
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore
      }
    }
  }
}

function assertRegularDbFile(dbPath: string, platform: NodeJS.Platform): void {
  let st: RootHostFileStat;
  try {
    st = lstatSync(dbPath);
  } catch {
    throw new CdcRootHostError("root_host_db_missing");
  }
  if (st.isSymbolicLink() || !st.isFile() || (platform !== "win32" && st.nlink !== 1)) {
    throw new CdcRootHostError("root_host_unsafe_permissions");
  }
}

function hasTable(db: DatabaseSync, tableName: string): boolean {
  return Boolean(db.prepare("SELECT 1 FROM main.sqlite_master WHERE type='table' AND name=?").get(tableName));
}

function countTableIfExists(db: DatabaseSync, tableName: string, whereClause = ""): number {
  if (!hasTable(db, tableName)) return 0;
  const sql = whereClause ? `SELECT count(*) AS cnt FROM ${tableName} WHERE ${whereClause}` : `SELECT count(*) AS cnt FROM ${tableName}`;
  const row = db.prepare(sql).get() as { cnt?: unknown } | undefined;
  return typeof row?.cnt === "number" ? row.cnt : Number(row?.cnt ?? 0);
}

function readDeletedSubjects(db: DatabaseSync): DeletedSubjectRow[] {
  if (!hasTable(db, "deleted_subjects")) return [];
  const rows = db.prepare("SELECT issuer, subject, deleted_at FROM deleted_subjects").all() as Array<Record<string, unknown>>;
  return rows.map((r) => ({
    issuer: String(r.issuer ?? ""),
    subject: String(r.subject ?? ""),
    deleted_at: Number(r.deleted_at ?? 0),
  }));
}

function readFeishuRouting(db: DatabaseSync): { bindings: FeishuBindingRow[]; claims: FeishuGroupClaimRow[] } {
  const bindings: FeishuBindingRow[] = hasTable(db, "feishu_account_bindings")
    ? (db
        .prepare("SELECT app_id, tenant_key, open_id, issuer, subject, enabled, version FROM feishu_account_bindings")
        .all() as Array<Record<string, unknown>>).map((r) => ({
        app_id: String(r.app_id ?? ""),
        tenant_key: String(r.tenant_key ?? ""),
        open_id: String(r.open_id ?? ""),
        issuer: String(r.issuer ?? ""),
        subject: String(r.subject ?? ""),
        enabled: Number(r.enabled ?? 0),
        version: Number(r.version ?? 0),
      }))
    : [];
  const claims: FeishuGroupClaimRow[] = hasTable(db, "feishu_group_claims")
    ? (db
        .prepare("SELECT app_id, tenant_key, chat_id, issuer, subject, actor_open_id, enabled FROM feishu_group_claims")
        .all() as Array<Record<string, unknown>>).map((r) => ({
        app_id: String(r.app_id ?? ""),
        tenant_key: String(r.tenant_key ?? ""),
        chat_id: String(r.chat_id ?? ""),
        issuer: String(r.issuer ?? ""),
        subject: String(r.subject ?? ""),
        actor_open_id: String(r.actor_open_id ?? ""),
        enabled: Number(r.enabled ?? 0),
      }))
    : [];
  return { bindings, claims };
}

function pathsOverlap(a: string, b: string, platform: NodeJS.Platform): boolean {
  const normA = platform === "win32" ? a.toLowerCase() : a;
  const normB = platform === "win32" ? b.toLowerCase() : b;
  const relAB = path.relative(normA, normB);
  const relBA = path.relative(normB, normA);
  return (
    normA === normB
    || (relAB !== "" && !relAB.startsWith("..") && !path.isAbsolute(relAB))
    || (relBA !== "" && !relBA.startsWith("..") && !path.isAbsolute(relBA))
  );
}

/**
 * Validates opt-in decoupled root host mode (`NEX_CORE_CDC_ROOT_HOST_DIR`).
 *
 * - Default OFF: when unset, preserves legacy root behavior unless `legacyRootDir`
 *   already carries a persisted `.nex-handoff-fence` marker (which refuses startup
 *   so dropping config can never resurrect a frozen root workspace).
 * - Never auto-creates, copies, or modifies any database or credential file.
 * - Verifies host directory permissions, manifest, non-business host isolation,
 *   public core_id, issuer+subject identity, and shared data consistency read-only.
 */
export function prepareDecoupledRootHost(options: PrepareRootHostOptions): DecoupledRootHostPlan {
  const platform = options.platform ?? process.platform;
  const rawHostDir = options.hostDir !== undefined ? options.hostDir : process.env[CDC_ROOT_HOST_DIR_ENV];
  const pin = path.join(options.legacyRootDir, ROOT_HOST_PIN);
  if (rawHostDir === undefined || rawHostDir.trim() === "") {
    try {
      lstatSync(pin);
      throw new CdcRootHostError("root_already_fenced_requires_host");
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw new CdcRootHostError("root_already_fenced_requires_host");
    }
    if (hasWorkspaceFenceMarker(options.legacyRootDir)) {
      throw new CdcRootHostError("root_already_fenced_requires_host");
    }
    return { mode: "legacy" };
  }

  const hostDir = rawHostDir.trim();
  if (hostDir.includes("\0") || !path.isAbsolute(hostDir)) {
    throw new CdcRootHostError("invalid_root_host_dir");
  }

  let hostDirStat: RootHostFileStat;
  try {
    hostDirStat = lstatSync(hostDir);
  } catch {
    throw new CdcRootHostError("root_host_not_ready");
  }
  validateRootHostDirSecurity(hostDirStat, options);

  let realHostDir: string;
  let realLegacyDir: string;
  try {
    realHostDir = realpathSync(hostDir);
    realLegacyDir = realpathSync(options.legacyRootDir);
  } catch {
    throw new CdcRootHostError("invalid_root_host_dir");
  }
  if (pathsOverlap(realHostDir, realLegacyDir, platform)) {
    throw new CdcRootHostError("invalid_root_host_dir");
  }

  const manifestBytes = readPrivateHostFile(path.join(hostDir, ROOT_HOST_MANIFEST_FILENAME), hostDirStat, options);
  const manifest = parseRootHostManifestBytes(manifestBytes);
  const expected = createHash("sha256").update(realHostDir).update("\0").update(manifestBytes).digest("hex");
  if (!readPrivateHostFile(pin, lstatSync(realLegacyDir), options).equals(Buffer.from(`${expected}\n`))) {
    throw new CdcRootHostError("root_host_identity_mismatch");
  }
  const legacyDbPath = path.join(realLegacyDir, "core.db");
  const hostDbPath = path.join(realHostDir, "core.db");
  assertRegularDbFile(legacyDbPath, platform);
  assertRegularDbFile(hostDbPath, platform);

  let legacyDb: DatabaseSync | undefined;
  let hostDb: DatabaseSync | undefined;
  try {
    legacyDb = new DatabaseSync(legacyDbPath, { readOnly: true });
    hostDb = new DatabaseSync(hostDbPath, { readOnly: true });

    const legacyWs = legacyDb.prepare("SELECT core_id FROM workspaces").get() as { core_id?: unknown } | undefined;
    const hostWs = hostDb.prepare("SELECT core_id FROM workspaces").get() as { core_id?: unknown } | undefined;
    if (
      typeof legacyWs?.core_id !== "string"
      || legacyWs.core_id !== manifest.publicCoreId
      || typeof hostWs?.core_id !== "string"
      || hostWs.core_id !== manifest.publicCoreId
    ) {
      throw new CdcRootHostError("root_host_identity_mismatch");
    }

    const legacyProvider = legacyDb
      .prepare("SELECT base_url FROM identity_provider WHERE id=1")
      .get() as { base_url?: unknown } | undefined;
    if (typeof legacyProvider?.base_url !== "string" || legacyProvider.base_url.length === 0) {
      throw new CdcRootHostError("root_host_identity_mismatch");
    }
    const issuer = legacyProvider.base_url;
    if (sha256Utf8(issuer) !== manifest.issuerSha256) {
      throw new CdcRootHostError("root_host_identity_mismatch");
    }

    const verifiedRoot = verifyWorkspaceIdentity(legacyDb, issuer);
    if (!verifiedRoot.ok || verifiedRoot.workspaceKey !== manifest.legacyRootKey) {
      throw new CdcRootHostError("root_host_identity_mismatch");
    }

    // Refuse decoupling if legacy root owns an active shared Feishu app transport.
    const sharedAppId = options.sharedFeishuAppId?.trim();
    if (sharedAppId && hasTable(legacyDb, "personal_feishu_apps") && hasTable(legacyDb, "personal_connectors")) {
      const activeShared = legacyDb
        .prepare("SELECT 1 FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.app_id=? AND c.enabled=1")
        .get(sharedAppId);
      if (activeShared) {
        throw new CdcRootHostError("root_host_shared_feishu_conflict");
      }
    }

    // Verify dedicated host DB is strictly a shared control host (never a user business workspace).
    const hostProvider = hostDb
      .prepare("SELECT base_url, connected, external_identity_id FROM identity_provider WHERE id=1")
      .get() as { base_url?: unknown; connected?: unknown; external_identity_id?: unknown } | undefined;
    if (
      !hostProvider
      || hostProvider.base_url !== issuer
      || hostProvider.connected !== 0
      || hostProvider.external_identity_id !== null
    ) {
      throw new CdcRootHostError("root_host_not_isolated");
    }
    if (
      countTableIfExists(hostDb, "external_identities") > 0
      || countTableIfExists(hostDb, "user_sessions", "protocol <> 'local'") > 0
      || countTableIfExists(hostDb, "device_credentials") > 0
      || countTableIfExists(hostDb, "personal_feishu_apps") > 0
      || countTableIfExists(hostDb, "personal_connectors") > 0
    ) {
      throw new CdcRootHostError("root_host_not_isolated");
    }

    // Verify deleted_subjects baseline matches manifest and host DB holds a strict superset.
    const legacyDeleted = readDeletedSubjects(legacyDb);
    if (digestDeletedSubjects(legacyDeleted) !== manifest.deletedSubjectsSha256) {
      throw new CdcRootHostError("root_host_shared_data_mismatch");
    }
    if (!hasTable(hostDb, "deleted_subjects")) {
      throw new CdcRootHostError("root_host_shared_data_mismatch");
    }
    const hostDeleted = readDeletedSubjects(hostDb);
    const hostDeletedMap = new Map<string, number>();
    for (const row of hostDeleted) {
      hostDeletedMap.set(`${row.issuer}\0${row.subject}`, row.deleted_at);
    }
    for (const row of legacyDeleted) {
      if (hostDeletedMap.get(`${row.issuer}\0${row.subject}`) !== row.deleted_at) {
        throw new CdcRootHostError("root_host_shared_data_mismatch");
      }
    }

    if (hostDeletedMap.has(`${issuer}\0${verifiedRoot.subject}`)) throw new CdcRootHostError("root_host_identity_mismatch");
    // Shared-channel state cannot be transferred by the personal workspace importer.
    for (const table of ["feishu_account_bindings", "feishu_account_codes", "feishu_group_claims", "feishu_group_members", "feishu_router_inbox"]) {
      if (countTableIfExists(legacyDb, table) > 0 || countTableIfExists(hostDb, table) > 0) {
        throw new CdcRootHostError("root_host_shared_feishu_conflict");
      }
    }
    const legacyFeishu = readFeishuRouting(legacyDb);
    if (digestFeishuRouting(legacyFeishu.bindings, legacyFeishu.claims) !== manifest.feishuRoutingSha256) {
      throw new CdcRootHostError("root_host_shared_data_mismatch");
    }

    // Ensure no conflicting child workspace directory exists with the same identity key as legacy root.
    const duplicateChildDir = path.join(realLegacyDir, "account-workspaces", manifest.legacyRootKey);
    if (existsSync(duplicateChildDir)) {
      throw new CdcRootHostError("root_host_duplicate_workspace");
    }

    return {
      mode: "decoupled",
      hostDir: realHostDir,
      legacyRootDir: realLegacyDir,
      legacyRootKey: manifest.legacyRootKey,
      legacyRootSubject: verifiedRoot.subject,
      publicCoreId: manifest.publicCoreId,
      issuer,
    };
  } catch (error) {
    if (error instanceof CdcRootHostError) throw error;
    throw new CdcRootHostError("root_host_shared_data_mismatch");
  } finally {
    try {
      hostDb?.close();
    } catch {
      // ignore
    }
    try {
      legacyDb?.close();
    } catch {
      // ignore
    }
  }
}
