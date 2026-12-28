import { createHash, randomBytes } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import { deriveWorkspaceKey } from "./control.ts";
import { WORKSPACE_FENCE_FILENAME, formatWorkspaceFenceMarker, writeImmutablePrivateFile } from "./fence.ts";
import {
  CdcRootHostError,
  ROOT_HOST_MANIFEST_FILENAME,
  ROOT_HOST_MANIFEST_VERSION,
  digestDeletedSubjects,
  digestFeishuRouting,
  formatRootHostManifest,
  parseRootHostManifestBytes,
  prepareDecoupledRootHost,
  validateRootHostDirSecurity,
  validateRootHostFileSecurity,
  type DeletedSubjectRow,
  type RootHostFileStat,
} from "./root.ts";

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
const ISSUER_SHA = createHash("sha256").update(ISSUER, "utf8").digest("hex");
const PUBLIC_CORE_ID = "core-public-1234";
const ROOT_SUBJECT = "sub-legacy-root-owner";
const ROOT_KEY = deriveWorkspaceKey(ISSUER, ROOT_SUBJECT);
const GEN_A = "a".repeat(32);
const SHADOW_WID = "11111111-2222-4333-8444-555555555555";
const CUT_ID = "22222222-3333-4444-8555-666666666666";

function makePrivateDir(prefix = "nex-root-host-"): string {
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

function initCoreSchema(db: DatabaseSync): void {
  db.exec(`
    CREATE TABLE workspaces (id TEXT PRIMARY KEY, core_id TEXT NOT NULL) STRICT;
    CREATE TABLE identity_provider (
      id INTEGER PRIMARY KEY,
      type TEXT NOT NULL,
      base_url TEXT NOT NULL,
      display_name TEXT NOT NULL,
      connected INTEGER NOT NULL DEFAULT 0,
      external_identity_id TEXT,
      CHECK(connected=0 OR external_identity_id IS NOT NULL)
    ) STRICT;
    CREATE TABLE external_identities (
      id TEXT PRIMARY KEY,
      user_id TEXT NOT NULL,
      protocol TEXT NOT NULL,
      issuer TEXT NOT NULL,
      subject TEXT NOT NULL,
      status TEXT NOT NULL
    ) STRICT;
    CREATE TABLE user_sessions (
      id TEXT PRIMARY KEY,
      protocol TEXT NOT NULL
    ) STRICT;
    CREATE TABLE device_credentials (
      id TEXT PRIMARY KEY
    ) STRICT;
    CREATE TABLE personal_connectors (
      id TEXT PRIMARY KEY,
      enabled INTEGER NOT NULL DEFAULT 1
    ) STRICT;
    CREATE TABLE personal_feishu_apps (
      app_id TEXT PRIMARY KEY,
      connector_id TEXT NOT NULL
    ) STRICT;
    CREATE TABLE deleted_subjects (
      issuer TEXT NOT NULL,
      subject TEXT NOT NULL,
      deleted_at INTEGER NOT NULL,
      PRIMARY KEY(issuer, subject)
    ) STRICT;
    CREATE TABLE feishu_account_bindings (
      app_id TEXT NOT NULL,
      tenant_key TEXT NOT NULL,
      open_id TEXT NOT NULL,
      issuer TEXT NOT NULL,
      subject TEXT NOT NULL,
      enabled INTEGER NOT NULL DEFAULT 1,
      version INTEGER NOT NULL DEFAULT 1,
      PRIMARY KEY(app_id, tenant_key, open_id)
    ) STRICT;
    CREATE TABLE feishu_group_claims (
      app_id TEXT NOT NULL,
      tenant_key TEXT NOT NULL,
      chat_id TEXT NOT NULL,
      issuer TEXT NOT NULL,
      subject TEXT NOT NULL,
      actor_open_id TEXT NOT NULL,
      enabled INTEGER NOT NULL DEFAULT 1,
      PRIMARY KEY(app_id, tenant_key, chat_id)
    ) STRICT;
  `);
}

function createDecoupledFixture(options?: {
  deletedRows?: DeletedSubjectRow[];
  extraHostDeletedRows?: DeletedSubjectRow[];
  hostCoreId?: string;
  hostConnected?: number;
  hostExternalIdentityId?: string | null;
  hostUserSessionProtocol?: string;
  legacySharedFeishuAppId?: string;
}) {
  const legacyDir = makePrivateDir("nex-legacy-root-");
  const hostDir = makePrivateDir("nex-shared-host-");
  const deletedRows = options?.deletedRows ?? [{ issuer: ISSUER, subject: "sub-deleted-1", deleted_at: 1700000000000 }];

  const legacyDb = new DatabaseSync(path.join(legacyDir, "core.db"));
  initCoreSchema(legacyDb);
  legacyDb.prepare("INSERT INTO workspaces(id, core_id) VALUES('personal', ?)").run(PUBLIC_CORE_ID);
  legacyDb.prepare("INSERT INTO identity_provider(id,type,base_url,display_name,connected,external_identity_id) VALUES(1,'nex-user',?,'NexorAI',1,'ext-root')").run(ISSUER);
  legacyDb.prepare("INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status) VALUES('ext-root','owner','native-v1',?,?,'active')").run(ISSUER, ROOT_SUBJECT);
  for (const row of deletedRows) {
    legacyDb.prepare("INSERT INTO deleted_subjects(issuer,subject,deleted_at) VALUES(?,?,?)").run(row.issuer, row.subject, row.deleted_at);
  }
  if (options?.legacySharedFeishuAppId) {
    legacyDb.prepare("INSERT INTO personal_connectors(id, enabled) VALUES('conn-1', 1)").run();
    legacyDb.prepare("INSERT INTO personal_feishu_apps(app_id, connector_id) VALUES(?, 'conn-1')").run(options.legacySharedFeishuAppId);
  }
  legacyDb.close();

  const hostDb = new DatabaseSync(path.join(hostDir, "core.db"));
  initCoreSchema(hostDb);
  hostDb.prepare("INSERT INTO workspaces(id, core_id) VALUES('personal', ?)").run(options?.hostCoreId ?? PUBLIC_CORE_ID);
  hostDb.prepare("INSERT INTO identity_provider(id,type,base_url,display_name,connected,external_identity_id) VALUES(1,'nex-user',?,'NexorAI',?,?)")
    .run(ISSUER, options?.hostConnected ?? 0, options?.hostExternalIdentityId ?? null);
  hostDb.prepare("INSERT INTO user_sessions(id, protocol) VALUES('desktop-owner', 'local')").run();
  if (options?.hostUserSessionProtocol) {
    hostDb.prepare("INSERT INTO user_sessions(id, protocol) VALUES('user-sess', ?)").run(options.hostUserSessionProtocol);
  }
  for (const row of [...deletedRows, ...(options?.extraHostDeletedRows ?? [])]) {
    hostDb.prepare("INSERT INTO deleted_subjects(issuer,subject,deleted_at) VALUES(?,?,?)").run(row.issuer, row.subject, row.deleted_at);
  }
  hostDb.close();

  const manifest = formatRootHostManifest({
    legacyRootKey: ROOT_KEY,
    publicCoreId: PUBLIC_CORE_ID,
    issuerSha256: ISSUER_SHA,
    deletedSubjectsSha256: digestDeletedSubjects(deletedRows),
    feishuRoutingSha256: digestFeishuRouting([], []),
  });
  writePrivateAtomic(path.join(hostDir, ROOT_HOST_MANIFEST_FILENAME), manifest);
  const pin = createHash("sha256").update(realpathSync(hostDir)).update("\0").update(manifest).digest("hex");
  writePrivateAtomic(path.join(legacyDir, ".nex-root-host-pin"), Buffer.from(`${pin}\n`));

  return { legacyDir, hostDir };
}

function makeStat(overrides: Partial<RootHostFileStat> & { file?: boolean; dir?: boolean; symlink?: boolean } = {}): RootHostFileStat {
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
  };
}

describe("Decoupled root host opt-in verification", () => {
  it("parses strict manifest format and enforces POSIX 0700/0600/nlink=1 security", () => {
    const manifestBytes = formatRootHostManifest({
      legacyRootKey: ROOT_KEY,
      publicCoreId: PUBLIC_CORE_ID,
      issuerSha256: ISSUER_SHA,
      deletedSubjectsSha256: digestDeletedSubjects([]),
      feishuRoutingSha256: digestFeishuRouting([], []),
    });
    expect(parseRootHostManifestBytes(manifestBytes)).toMatchObject({
      version: ROOT_HOST_MANIFEST_VERSION,
      legacyRootKey: ROOT_KEY,
      publicCoreId: PUBLIC_CORE_ID,
      issuerSha256: ISSUER_SHA,
    });

    expect(() => parseRootHostManifestBytes(Buffer.from(manifestBytes.toString("ascii").replace("\n", "\r\n"), "ascii"))).toThrow(CdcRootHostError);
    expect(() => parseRootHostManifestBytes(Buffer.from("bad\n", "ascii"))).toThrow(CdcRootHostError);

    const okDir = makeStat({ file: false, dir: true, mode: 0o040700, uid: 1000, size: 4096 });
    const okFile = makeStat({ file: true, dir: false, mode: 0o100600, uid: 1000, nlink: 1, size: 200 });
    expect(() => validateRootHostDirSecurity(okDir, { platform: "linux", uid: 1000 })).not.toThrow();
    expect(() => validateRootHostFileSecurity(okFile, okDir, 512, { platform: "linux", uid: 1000 })).not.toThrow();
    expect(() => validateRootHostDirSecurity(makeStat({ file: false, dir: true, mode: 0o040755 }), { platform: "linux", uid: 1000 })).toThrow(CdcRootHostError);
    expect(() => validateRootHostFileSecurity(makeStat({ nlink: 2 }), okDir, 512, { platform: "linux", uid: 1000 })).toThrow(CdcRootHostError);
    expect(() => validateRootHostFileSecurity(makeStat({ symlink: true }), okDir, 512, { platform: "linux", uid: 1000 })).toThrow(CdcRootHostError);
  });

  it("stays legacy by default and refuses startup if frozen root restarts with host config dropped", () => {
    const pinned = createDecoupledFixture();
    expect(() => prepareDecoupledRootHost({ legacyRootDir: pinned.legacyDir, hostDir: "" })).toThrow(CdcRootHostError);
    const legacyDir = makePrivateDir("nex-unconfigured-");
    expect(prepareDecoupledRootHost({ legacyRootDir: legacyDir, hostDir: "" })).toEqual({ mode: "legacy" });

    writeImmutablePrivateFile(
      path.join(legacyDir, WORKSPACE_FENCE_FILENAME),
      formatWorkspaceFenceMarker({
        workspaceKey: ROOT_KEY,
        generation: GEN_A,
        shadowWid: SHADOW_WID,
        cutId: CUT_ID,
        cutEpoch: 1,
      }),
    );

    let caught: unknown;
    try {
      prepareDecoupledRootHost({ legacyRootDir: legacyDir, hostDir: "" });
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(CdcRootHostError);
    expect((caught as CdcRootHostError).code).toBe("root_already_fenced_requires_host");
    expect((caught as Error).message).not.toContain(legacyDir);
    expect((caught as Error).message).not.toContain(ROOT_SUBJECT);
  });

  it("accepts a pre-provisioned isolated host with superset deleted_subjects and rejects every safety violation", () => {
    const valid = createDecoupledFixture({
      extraHostDeletedRows: [{ issuer: ISSUER, subject: "sub-deleted-after-decouple", deleted_at: 1700000009999 }],
    });
    const plan = prepareDecoupledRootHost({ legacyRootDir: valid.legacyDir, hostDir: valid.hostDir });
    expect(plan).toMatchObject({
      mode: "decoupled",
      legacyRootKey: ROOT_KEY,
      legacyRootSubject: ROOT_SUBJECT,
      publicCoreId: PUBLIC_CORE_ID,
      issuer: ISSUER,
    });

    // Reject overlapping hostDir inside legacyDir
    const nested = path.join(valid.legacyDir, "nested-host");
    mkdirSync(nested, { mode: 0o700 });
    expect(() => prepareDecoupledRootHost({ legacyRootDir: valid.legacyDir, hostDir: nested })).toThrow(CdcRootHostError);

    // Reject missing host DB (never auto-creates)
    const emptyHost = makePrivateDir("nex-empty-host-");
    writePrivateAtomic(
      path.join(emptyHost, ROOT_HOST_MANIFEST_FILENAME),
      formatRootHostManifest({
        legacyRootKey: ROOT_KEY,
        publicCoreId: PUBLIC_CORE_ID,
        issuerSha256: ISSUER_SHA,
        deletedSubjectsSha256: digestDeletedSubjects([]),
        feishuRoutingSha256: digestFeishuRouting([], []),
      }),
    );
    expect(() => prepareDecoupledRootHost({ legacyRootDir: valid.legacyDir, hostDir: emptyHost })).toThrow(CdcRootHostError);

    // Reject host carrying user sessions or wrong coreId or an identity binding
    const withUserSession = createDecoupledFixture({ hostUserSessionProtocol: "native-v1" });
    expect(() => prepareDecoupledRootHost({ legacyRootDir: withUserSession.legacyDir, hostDir: withUserSession.hostDir })).toThrow(CdcRootHostError);

    const wrongCoreId = createDecoupledFixture({ hostCoreId: "other-core-id" });
    expect(() => prepareDecoupledRootHost({ legacyRootDir: wrongCoreId.legacyDir, hostDir: wrongCoreId.hostDir })).toThrow(CdcRootHostError);

    const boundHost = createDecoupledFixture({ hostConnected: 1, hostExternalIdentityId: "ext-foreign" });
    expect(() => prepareDecoupledRootHost({ legacyRootDir: boundHost.legacyDir, hostDir: boundHost.hostDir })).toThrow(CdcRootHostError);

    // Reject active shared Feishu app owned by legacy root
    const sharedFeishu = createDecoupledFixture({ legacySharedFeishuAppId: "cli_shared_app" });
    try {
      prepareDecoupledRootHost({
        legacyRootDir: sharedFeishu.legacyDir,
        hostDir: sharedFeishu.hostDir,
        sharedFeishuAppId: "cli_shared_app",
      });
      expect.unreachable("expected shared feishu conflict");
    } catch (error) {
      expect(error).toBeInstanceOf(CdcRootHostError);
      expect((error as CdcRootHostError).code).toBe("root_host_shared_feishu_conflict");
    }

    // Reject duplicate child workspace directory matching legacyRootKey
    mkdirSync(path.join(valid.legacyDir, "account-workspaces", ROOT_KEY), { recursive: true, mode: 0o700 });
    try {
      prepareDecoupledRootHost({ legacyRootDir: valid.legacyDir, hostDir: valid.hostDir });
      expect.unreachable("expected duplicate workspace error");
    } catch (error) {
      expect(error).toBeInstanceOf(CdcRootHostError);
      expect((error as CdcRootHostError).code).toBe("root_host_duplicate_workspace");
    }
  });
});
