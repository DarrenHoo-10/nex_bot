import { existsSync, lstatSync, mkdirSync } from "node:fs";
import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import { createCipheriv, createDecipheriv, randomBytes } from "node:crypto";
import path from "node:path";
import { DeviceNode, type AgentModeOptions, type DeviceNodeRuntimeOptions } from "./node.ts";
import type { Row } from "./node-utils.ts";

function sealer(key: Buffer) {
  if (key.length !== 32) throw new Error("Invalid client vault key");
  return {
    encrypt(value: string) { const iv = randomBytes(12), cipher = createCipheriv("aes-256-gcm", key, iv); return Buffer.concat([iv, cipher.update(value), cipher.final(), cipher.getAuthTag()]).toString("base64"); },
    decrypt(value: string) { const bytes = Buffer.from(value, "base64"), cipher = createDecipheriv("aes-256-gcm", key, bytes.subarray(0, 12)); cipher.setAuthTag(bytes.subarray(-16)); return Buffer.concat([cipher.update(bytes.subarray(12, -16)), cipher.final()]).toString("utf8"); },
  };
}
function assertNotSymlinkIfPresent(target: string): void {
  try {
    if (lstatSync(target).isSymbolicLink()) {
      throw new Error(`Refusing to open symlinked database/directory path: ${path.basename(target)}`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return;
    throw error;
  }
}

function openSecrets(dir: string) {
  const dbPath = path.join(dir, "device-secrets.db");
  const guarded = [dir, dbPath, `${dbPath}-wal`, `${dbPath}-shm`];
  for (const target of guarded) assertNotSymlinkIfPresent(target);
  mkdirSync(dir, { recursive: true });
  for (const target of guarded) assertNotSymlinkIfPresent(target);
  const db = new DatabaseSync(dbPath);
  db.exec("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000; CREATE TABLE IF NOT EXISTS secrets(id TEXT PRIMARY KEY,ciphertext TEXT NOT NULL) STRICT;");
  return db;
}

// Thin clients store only a device execution journal and encrypted connection
// grants. They do not create a Core database or run an Agent/memory service.
export function createClientNode(
  dir: string,
  key: Buffer,
  changed: () => void,
  expectedOrigin?: string,
  options: {
    autoConnect?: boolean;
    /** Agent mode: true, or overrides for tests. Off by default. */
    cliAgents?: boolean | AgentModeOptions;
  } & DeviceNodeRuntimeOptions = {},
) {
  const seal = sealer(key);
  const db = openSecrets(dir);
  const store = {
    dir,
    get(sql: string, ...args: SQLInputValue[]) { return db.prepare(sql).get(...args) as Row | undefined; },
    run(sql: string, ...args: SQLInputValue[]) { return db.prepare(sql).run(...args); },
    encrypt: seal.encrypt,
    decrypt: seal.decrypt,
  };
  const previous = store.get("SELECT ciphertext FROM secrets WHERE id='node-config'");
  if (previous && expectedOrigin && JSON.parse(store.decrypt(String(previous.ciphertext))).origin !== expectedOrigin) store.run("DELETE FROM secrets WHERE id='node-config'");
  const node = new DeviceNode(
    store,
    changed,
    options.autoConnect !== false,
    options.cliAgents ? (options.cliAgents === true ? {} : options.cliAgents) : null,
    {
      ...(options.computer ? { computer: options.computer } : {}),
      ...(options.collector ? { collector: options.collector } : {}),
      ...(options.streamMetricsDir ? { streamMetricsDir: options.streamMetricsDir } : {}),
      ...(options.fixtureMode !== undefined ? { fixtureMode: options.fixtureMode } : {}),
      ...(options.profileName !== undefined ? { profileName: options.profileName } : {}),
      ...(options.powerHelper !== undefined ? { powerHelper: options.powerHelper } : {}),
      ...(options.connection ? { connection: options.connection } : {}),
      ...(options.canAcceptNewWork ? { canAcceptNewWork: options.canAcceptNewWork } : {}),
      ...(options.canContinueActiveTurn ? { canContinueActiveTurn: options.canContinueActiveTurn } : {}),
      ...(options.onDisconnectRetry ? { onDisconnectRetry: options.onDisconnectRetry } : {}),
      ...(options.onSystemWake ? { onSystemWake: options.onSystemWake } : {}),
      ...(options.onScopeBound ? { onScopeBound: options.onScopeBound } : {}),
      ...(options.machineId ? { machineId: options.machineId } : {}),
      ...(options.nexbot ? { nexbot: options.nexbot } : {}),
      ...(options.onNexBotUpgrade ? { onNexBotUpgrade: options.onNexBotUpgrade } : {}),
    },
  );
  if (options.autoConnect === false) {
    const stored = store.get("SELECT ciphertext FROM secrets WHERE id='node-config'");
    if (stored) node.config = JSON.parse(store.decrypt(String(stored.ciphertext)));
  }
  let dbClosed = false;
  return {
    node,
    async close() {
      let nodeErr: unknown = null;
      let dbErr: unknown = null;
      try {
        await node.close();
      } catch (err) {
        nodeErr = err;
      } finally {
        if (!dbClosed) {
          dbClosed = true;
          try {
            db.close();
          } catch (err) {
            dbErr = err;
          }
        }
      }
      if (nodeErr) throw nodeErr;
      if (dbErr) throw dbErr;
    },
  };
}
/**
 * One encrypted record of a thin client's secrets, read or written without a DeviceNode. A DeviceNode marks
 * unfinished journal calls unknown when it starts, so only the one executor process may create it; the Linux
 * node's `status`, `pair` and `logout` commands go through these instead.
 */
export function readClientSecret(dir: string, key: Buffer, id: string): unknown {
  if (!existsSync(path.join(dir, "device-secrets.db"))) return undefined;
  const seal = sealer(key), db = openSecrets(dir);
  try {
    const row = db.prepare("SELECT ciphertext FROM secrets WHERE id=?").get(id) as Row | undefined;
    return row ? JSON.parse(seal.decrypt(String(row.ciphertext))) : undefined;
  } finally { db.close(); }
}
export function writeClientSecret(dir: string, key: Buffer, id: string, value: unknown) {
  const seal = sealer(key), db = openSecrets(dir);
  try { db.prepare("INSERT INTO secrets VALUES(?,?) ON CONFLICT(id) DO UPDATE SET ciphertext=excluded.ciphertext").run(id, seal.encrypt(JSON.stringify(value))); } finally { db.close(); }
}
export function deleteClientSecrets(dir: string, ids: readonly string[]) {
  if (!existsSync(path.join(dir, "device-secrets.db"))) return;
  const db = openSecrets(dir);
  try { for (const id of ids) db.prepare("DELETE FROM secrets WHERE id=?").run(id); } finally { db.close(); }
}
export function clearClientGrant(dir: string) {
  if (!existsSync(path.join(dir, "device-secrets.db"))) return;
  const db = new DatabaseSync(path.join(dir, "device-secrets.db"));
  try { db.prepare("DELETE FROM secrets WHERE id='node-config'").run(); } finally { db.close(); }
}
