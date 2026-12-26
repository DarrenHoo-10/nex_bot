// Local state of the Agent bridge (plan 3.8): `<data dir>/cli-agents.db`, next to
// node.db and independent of its migrations. Three small tables:
//   scan_files  per-session-file parse results, so a restart does not re-read every transcript
//   terminals   the herdr-core terminals Agent mode started, and how they ended
//   ops         results of Core's operations, so a re-sent opId is answered, not repeated
import { mkdirSync } from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";

/** Operation rows older than this are deleted. */
export const OPS_RETENTION_MS = 7 * 24 * 60 * 60 * 1000;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS archived_sessions (ref TEXT PRIMARY KEY) STRICT;
CREATE TABLE IF NOT EXISTS scan_files (path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL,
  engine TEXT NOT NULL, native_id TEXT NOT NULL, head_json TEXT NOT NULL, updated_at INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS terminals (address TEXT PRIMARY KEY, engine TEXT NOT NULL, native_id TEXT NOT NULL,
  cwd TEXT NOT NULL, created_at INTEGER NOT NULL, ended_at INTEGER, exit_code INTEGER) STRICT;
CREATE TABLE IF NOT EXISTS ops (op_id TEXT PRIMARY KEY, op TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('running','succeeded','failed')),
  result_json TEXT, created_at INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS client_messages (ref TEXT NOT NULL, client_message_id TEXT NOT NULL,
  text TEXT NOT NULL, result_json TEXT NOT NULL, created_at INTEGER NOT NULL,
  PRIMARY KEY (ref, client_message_id)) STRICT;
CREATE TABLE IF NOT EXISTS accounts (
  id TEXT PRIMARY KEY,
  engine TEXT NOT NULL CHECK (engine IN ('claude','codex','agy','zcode')),
  name TEXT NOT NULL,
  built_in INTEGER NOT NULL DEFAULT 0 CHECK (built_in IN (0,1)),
  is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0,1)),
  shared_home INTEGER NOT NULL DEFAULT 0 CHECK (shared_home IN (0,1)),
  main_dir TEXT NOT NULL DEFAULT '',
  config_dir TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS accounts_engine_name ON accounts(engine, lower(name));
CREATE UNIQUE INDEX IF NOT EXISTS accounts_engine_default ON accounts(engine) WHERE is_default = 1;
CREATE TABLE IF NOT EXISTS session_accounts (
  ref TEXT PRIMARY KEY,
  account_id TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
`;

export interface ScanFileRow {
  path: string;
  size: number;
  mtimeMs: number;
  engine: string;
  nativeId: string;
  head: unknown;
  updatedAt: number;
}

export interface TerminalRow {
  address: string;
  engine: string;
  nativeId: string;
  cwd: string;
  accountId: string | null;
  instance?: string;
  effort?: string;
  createdAt: number;
  endedAt: number | null;
  exitCode: number | null;
}

export interface StoredAccountRow {
  id: string;
  engine: "claude" | "codex" | "agy" | "zcode";
  name: string;
  builtIn: boolean;
  isDefault: boolean;
  sharedHome: boolean;
  mainDir: string;
  configDir: string;
  createdAt: number;
  updatedAt: number;
}

/** What a finished operation answered; stored and replayed as is. */
export interface StoredReply {
  ok: boolean;
  result?: Record<string, unknown>;
  error?: { code: string; message?: string };
}

export type OpEntry =
  | { state: "new" }
  /** the row says running but nobody is working on it: the process died in between */
  | { state: "running"; op: string }
  | { state: "done"; op: string; reply: StoredReply };

type Row = Record<string, unknown>;

export class CliLocalStore {
  private readonly db: DatabaseSync;
  private readonly sessionAccounts = new Map<string, string>();
  private closed = false;

  /** `file` is the database path, or ":memory:". */
  constructor(file: string, private readonly clock: () => number = Date.now) {
    if (file !== ":memory:") mkdirSync(path.dirname(file), { recursive: true });
    this.db = new DatabaseSync(file);
    this.db.exec("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;");
    this.db.exec(SCHEMA);
    const termCols = this.db.prepare("PRAGMA table_info(terminals)").all() as Row[];
    for (const column of ["account_id", "instance", "effort"]) {
      if (!termCols.some(c => c.name === column)) this.db.exec(`ALTER TABLE terminals ADD COLUMN ${column} TEXT`);
    }
    // A row still `running` at open belongs to a process that no longer exists.
    const fail = JSON.stringify({ ok: false, error: { code: "unknown", message: "the device restarted during the operation" } });
    this.db.prepare("UPDATE ops SET status='failed', result_json=? WHERE status='running'").run(fail);
    this.pruneOps();
    for (const row of this.db.prepare("SELECT ref, account_id FROM session_accounts").all() as Row[]) {
      if (typeof row.ref === "string" && typeof row.account_id === "string") {
        this.sessionAccounts.set(row.ref, row.account_id);
      }
    }
  }

  get isClosed(): boolean {
    return this.closed;
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    try {
      this.db.close();
    } catch {
      // already closed
    }
  }

  // -- ops ------------------------------------------------------------------

  /** Claims `opId`. `{state: "new"}` means the caller must run it (and later call
   * finishOp); anything else is the earlier outcome. */
  beginOp(opId: string, op: string): OpEntry {
    const insert = this.db.prepare("INSERT OR IGNORE INTO ops(op_id, op, status, created_at) VALUES (?, ?, 'running', ?)").run(opId, op, this.clock());
    if (Number(insert.changes) === 1) return { state: "new" };
    return this.opEntry(opId) ?? { state: "new" };
  }

  opEntry(opId: string): OpEntry | null {
    const row = this.db.prepare("SELECT op, status, result_json FROM ops WHERE op_id=?").get(opId) as Row | undefined;
    if (!row) return null;
    if (row.status === "running") return { state: "running", op: String(row.op) };
    try {
      return { state: "done", op: String(row.op), reply: JSON.parse(String(row.result_json)) as StoredReply };
    } catch {
      return { state: "done", op: String(row.op), reply: { ok: false, error: { code: "unknown" } } };
    }
  }

  finishOp(opId: string, reply: StoredReply): void {
    if (this.closed) return;
    this.db.prepare("UPDATE ops SET status=?, result_json=? WHERE op_id=?").run(reply.ok ? "succeeded" : "failed", JSON.stringify(reply), opId);
  }

  /** The operation never reached a side effect (rejected up front): forget it so a re-send runs again. */
  forgetOp(opId: string): void {
    this.db.prepare("DELETE FROM ops WHERE op_id=? AND status='running'").run(opId);
  }

  pruneOps(): number {
    const cutoff = this.clock() - OPS_RETENTION_MS;
    const removed = Number(this.db.prepare("DELETE FROM ops WHERE created_at<?").run(cutoff).changes);
    this.db.prepare("DELETE FROM client_messages WHERE created_at<?").run(cutoff);
    return removed;
  }

  /** A Core outbox entry can be replayed with a new op id after a lost reply.
   * Keep the accepted result keyed by the durable client message id so a retry
   * never pastes the same prompt into Codex twice. */
  clientMessage(ref: string, clientMessageId: string): StoredReply | null {
    const row = this.db.prepare("SELECT result_json FROM client_messages WHERE ref=? AND client_message_id=?").get(ref, clientMessageId) as Row | undefined;
    if (!row) return null;
    try { return JSON.parse(String(row.result_json)) as StoredReply; }
    catch { return { ok: false, error: { code: "unknown" } }; }
  }

  rememberClientMessage(ref: string, clientMessageId: string, text: string, reply: StoredReply): void {
    this.db.prepare(
      `INSERT INTO client_messages(ref, client_message_id, text, result_json, created_at) VALUES (?, ?, ?, ?, ?)
       ON CONFLICT(ref, client_message_id) DO NOTHING`,
    ).run(ref, clientMessageId, text, JSON.stringify(reply), this.clock());
  }

  opCount(): number {
    return Number((this.db.prepare("SELECT COUNT(*) n FROM ops").get() as Row).n);
  }

  // -- terminals ------------------------------------------------------------

  upsertTerminal(row: { address: string; engine: string; nativeId: string; cwd: string; accountId?: string | null; createdAt?: number; instance?: string; effort?: string }): void {
    this.db
      .prepare(
        `INSERT INTO terminals(address, engine, native_id, cwd, account_id, created_at, instance, effort) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(address) DO UPDATE SET engine=excluded.engine, native_id=excluded.native_id, cwd=excluded.cwd,
           instance=excluded.instance, effort=excluded.effort, account_id=COALESCE(excluded.account_id, terminals.account_id), ended_at=NULL, exit_code=NULL`,
      )
      .run(row.address, row.engine, row.nativeId, row.cwd, row.accountId ?? null, row.createdAt ?? this.clock(), row.instance ?? null, row.effort ?? null);
  }

  setTerminalEffort(address: string, instance: string, effort: string | undefined): void {
    this.db.prepare("UPDATE terminals SET effort=? WHERE address=? AND instance=? AND ended_at IS NULL").run(effort ?? null, address, instance);
  }

  // -- session_accounts -----------------------------------------------------

  setSessionAccount(ref: string, accountId: string): void {
    this.db
      .prepare(
        `INSERT INTO session_accounts(ref, account_id, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(ref) DO UPDATE SET account_id=excluded.account_id, updated_at=excluded.updated_at`,
      )
      .run(ref, accountId, this.clock());
    this.sessionAccounts.set(ref, accountId);
  }

  getSessionAccount(ref: string): string | null {
    return this.sessionAccounts.get(ref) ?? null;
  }

  // -- accounts -------------------------------------------------------------

  listAccounts(): StoredAccountRow[] {
    return (this.db.prepare("SELECT * FROM accounts ORDER BY engine, built_in DESC, created_at, id").all() as Row[]).map(toAccount);
  }

  getAccount(id: string): StoredAccountRow | null {
    const row = this.db.prepare("SELECT * FROM accounts WHERE id=?").get(id) as Row | undefined;
    return row ? toAccount(row) : null;
  }

  upsertAccount(row: {
    id: string;
    engine: StoredAccountRow["engine"];
    name: string;
    builtIn?: boolean;
    isDefault?: boolean;
    sharedHome?: boolean;
    mainDir?: string;
    configDir?: string;
  }): StoredAccountRow {
    const at = this.clock();
    const existing = this.getAccount(row.id);
    if (existing) {
      this.db
        .prepare(
          `UPDATE accounts SET name=?, shared_home=?, main_dir=?, config_dir=?, updated_at=? WHERE id=?`,
        )
        .run(
          row.name,
          existing.builtIn ? (existing.sharedHome ? 1 : 0) : (row.sharedHome ? 1 : 0),
          existing.builtIn ? existing.mainDir : (row.mainDir ?? ""),
          existing.builtIn ? existing.configDir : (row.configDir ?? ""),
          at,
          row.id,
        );
    } else {
      const hasDefault = Boolean(
        this.db.prepare("SELECT 1 FROM accounts WHERE engine=? AND is_default=1").get(row.engine),
      );
      const isDef = row.isDefault ?? !hasDefault;
      if (isDef) {
        this.db.prepare("UPDATE accounts SET is_default=0 WHERE engine=? AND is_default=1").run(row.engine);
      }
      this.db
        .prepare(
          `INSERT INTO accounts(id, engine, name, built_in, is_default, shared_home, main_dir, config_dir, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        )
        .run(
          row.id,
          row.engine,
          row.name,
          row.builtIn ? 1 : 0,
          isDef ? 1 : 0,
          row.sharedHome ? 1 : 0,
          row.mainDir ?? "",
          row.configDir ?? "",
          at,
          at,
        );
    }
    return this.getAccount(row.id)!;
  }

  ensureBuiltInAccount(engine: StoredAccountRow["engine"], id: string, sharedHome: boolean): void {
    const hasRow = this.db.prepare("SELECT 1 FROM accounts WHERE id=?").get(id);
    if (hasRow) return;
    const hasDefault = Boolean(
      this.db.prepare("SELECT 1 FROM accounts WHERE engine=? AND is_default=1").get(engine),
    );
    const at = this.clock();
    this.db
      .prepare(
        `INSERT OR IGNORE INTO accounts(id, engine, name, built_in, is_default, shared_home, main_dir, config_dir, created_at, updated_at)
         VALUES (?, ?, '默认', 1, ?, ?, '', '', ?, ?)`,
      )
      .run(id, engine, hasDefault ? 0 : 1, sharedHome ? 1 : 0, at, at);
  }

  setDefaultAccount(id: string): boolean {
    const row = this.getAccount(id);
    if (!row) return false;
    const at = this.clock();
    this.db.exec("BEGIN");
    try {
      this.db.prepare("UPDATE accounts SET is_default=0, updated_at=? WHERE engine=? AND is_default=1").run(at, row.engine);
      this.db.prepare("UPDATE accounts SET is_default=1, updated_at=? WHERE id=?").run(at, id);
      this.db.exec("COMMIT");
      return true;
    } catch (error) {
      this.db.exec("ROLLBACK");
      throw error;
    }
  }

  removeAccount(id: string): StoredAccountRow | null {
    const row = this.getAccount(id);
    if (!row || row.builtIn) return null;
    const at = this.clock();
    this.db.exec("BEGIN");
    try {
      this.db.prepare("DELETE FROM accounts WHERE id=?").run(id);
      if (row.isDefault) {
        const fallback = this.db
          .prepare("SELECT id FROM accounts WHERE engine=? ORDER BY built_in DESC, created_at LIMIT 1")
          .get(row.engine) as Row | undefined;
        if (fallback) {
          this.db.prepare("UPDATE accounts SET is_default=1, updated_at=? WHERE id=?").run(at, String(fallback.id));
        }
      }
      this.db.exec("COMMIT");
      return row;
    } catch (error) {
      this.db.exec("ROLLBACK");
      throw error;
    }
  }

  /** A Codex terminal learns its session id once the rollout shows up. */
  setNativeId(address: string, nativeId: string): void {
    this.db.prepare("UPDATE terminals SET native_id=? WHERE address=?").run(nativeId, address);
  }

  endTerminal(address: string, exitCode?: number | null): void {
    this.db
      .prepare("UPDATE terminals SET ended_at=COALESCE(ended_at, ?), exit_code=COALESCE(?, exit_code) WHERE address=?")
      .run(this.clock(), exitCode ?? null, address);
  }

  terminal(address: string): TerminalRow | null {
    const row = this.db.prepare("SELECT * FROM terminals WHERE address=?").get(address) as Row | undefined;
    return row ? toTerminal(row) : null;
  }

  openTerminals(): TerminalRow[] {
    return (this.db.prepare("SELECT * FROM terminals WHERE ended_at IS NULL ORDER BY created_at").all() as Row[]).map(toTerminal);
  }

  // -- scan files -----------------------------------------------------------

  isArchived(ref: string): boolean {
    return !!this.db.prepare("SELECT 1 FROM archived_sessions WHERE ref=?").get(ref);
  }

  setArchived(ref: string, archived: boolean): void {
    this.db.prepare(archived ? "INSERT OR IGNORE INTO archived_sessions(ref) VALUES (?)" : "DELETE FROM archived_sessions WHERE ref=?").run(ref);
  }

  putScanFile(row: ScanFileRow): void {
    this.db
      .prepare(
        `INSERT INTO scan_files(path, size, mtime_ms, engine, native_id, head_json, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(path) DO UPDATE SET size=excluded.size, mtime_ms=excluded.mtime_ms, engine=excluded.engine,
           native_id=excluded.native_id, head_json=excluded.head_json, updated_at=excluded.updated_at`,
      )
      .run(row.path, row.size, row.mtimeMs, row.engine, row.nativeId, JSON.stringify(row.head ?? null), row.updatedAt);
  }

  scanFile(file: string): ScanFileRow | null {
    const row = this.db.prepare("SELECT * FROM scan_files WHERE path=?").get(file) as Row | undefined;
    if (!row) return null;
    let head: unknown = null;
    try {
      head = JSON.parse(String(row.head_json));
    } catch {
      // an unreadable cache row is a cache miss
      return null;
    }
    return {
      path: String(row.path),
      size: Number(row.size),
      mtimeMs: Number(row.mtime_ms),
      engine: String(row.engine),
      nativeId: String(row.native_id),
      head,
      updatedAt: Number(row.updated_at),
    };
  }

  /** Drops every cached file that is not in `keep`. */
  pruneScanFiles(keep: Iterable<string>): number {
    const wanted = new Set(keep);
    let removed = 0;
    for (const row of this.db.prepare("SELECT path FROM scan_files").all() as Row[]) {
      const file = String(row.path);
      if (wanted.has(file)) continue;
      this.db.prepare("DELETE FROM scan_files WHERE path=?").run(file);
      removed += 1;
    }
    return removed;
  }
}

function toTerminal(row: Row): TerminalRow {
  return {
    address: String(row.address),
    engine: String(row.engine),
    nativeId: String(row.native_id),
    cwd: String(row.cwd),
    accountId: row.account_id === null || row.account_id === undefined ? null : String(row.account_id),
    ...(typeof row.instance === "string" ? { instance: row.instance } : {}),
    ...(typeof row.effort === "string" ? { effort: row.effort } : {}),
    createdAt: Number(row.created_at),
    endedAt: row.ended_at === null || row.ended_at === undefined ? null : Number(row.ended_at),
    exitCode: row.exit_code === null || row.exit_code === undefined ? null : Number(row.exit_code),
  };
}

function toAccount(row: Row): StoredAccountRow {
  return {
    id: String(row.id),
    engine: String(row.engine) as StoredAccountRow["engine"],
    name: String(row.name),
    builtIn: Number(row.built_in) === 1,
    isDefault: Number(row.is_default) === 1,
    sharedHome: Number(row.shared_home) === 1,
    mainDir: String(row.main_dir ?? ""),
    configDir: String(row.config_dir ?? ""),
    createdAt: Number(row.created_at),
    updatedAt: Number(row.updated_at),
  };
}
