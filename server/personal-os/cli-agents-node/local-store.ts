// Local state of the Agent bridge (plan 3.8): `<data dir>/cli-agents.db`, next to
// node.db and independent of its migrations. Three small tables:
//   scan_files  per-session-file parse results, so a restart does not re-read every transcript
//   terminals   the herdr-core terminals Agent mode started, and how they ended
//   ops         results of Core's operations, so a re-sent opId is answered, not repeated
import { mkdirSync } from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { parseCliAccountApi, parseCliAgyPool, type CliAccountApi, type CliAgyPool } from "../../../shared/cli-accounts.ts";
import { MAX_SESSIONS, type CliSessionRef } from "../../../shared/cli-agents.ts";
import type { LaunchProvenance, TerminalOriginSource } from "./ownership.ts";

/** Operation rows older than this are deleted. */
export const OPS_RETENTION_MS = 7 * 24 * 60 * 60 * 1000;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS archived_sessions (ref TEXT PRIMARY KEY) STRICT;
CREATE TABLE IF NOT EXISTS worker_archive_hints (
  scope_key TEXT NOT NULL, ref TEXT NOT NULL, PRIMARY KEY(scope_key, ref)
) STRICT;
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
  updated_at INTEGER NOT NULL,
  api_json TEXT,
  pool_json TEXT,
  team INTEGER NOT NULL DEFAULT 0 CHECK (team IN (0,1))
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS accounts_engine_name ON accounts(engine, lower(name));
CREATE UNIQUE INDEX IF NOT EXISTS accounts_engine_default ON accounts(engine) WHERE is_default = 1;
CREATE TABLE IF NOT EXISTS session_accounts (
  ref TEXT PRIMARY KEY,
  account_id TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS launch_provenance (
  launch_id TEXT PRIMARY KEY,
  scope_key TEXT NOT NULL,
  engine TEXT NOT NULL,
  native_id TEXT NOT NULL,
  provisional_ref TEXT,
  account_id TEXT,
  cwd TEXT NOT NULL DEFAULT '',
  config_dir TEXT NOT NULL DEFAULT '',
  origin_source TEXT NOT NULL CHECK (origin_source IN ('launched','scanned')),
  address TEXT,
  pid INTEGER,
  process_create_time TEXT,
  created_at INTEGER NOT NULL,
  ended_at INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS launch_provenance_address ON launch_provenance(scope_key, address);
CREATE INDEX IF NOT EXISTS launch_provenance_scope ON launch_provenance(scope_key, ended_at);
CREATE TABLE IF NOT EXISTS hc_endpoints (
  socket TEXT PRIMARY KEY,
  scope_key TEXT NOT NULL,
  session TEXT NOT NULL,
  generation INTEGER NOT NULL DEFAULT 1,
  registered_at INTEGER NOT NULL,
  retired_at INTEGER
) STRICT;
CREATE TABLE IF NOT EXISTS hc_endpoint_locks (
  socket TEXT PRIMARY KEY,
  owner_pid INTEGER NOT NULL,
  owner_token TEXT NOT NULL,
  acquired_at INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS pending_gone_requests (
  scope_key TEXT NOT NULL,
  request_id TEXT NOT NULL,
  recorded_at INTEGER NOT NULL,
  PRIMARY KEY (scope_key, request_id)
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
  launchId: string | null;
  scopeKey: string | null;
  originSource: TerminalOriginSource | null;
  pid: number | null;
  processCreateTime: string | null;
  configDir: string | null;
  createdAt: number;
  endedAt: number | null;
  exitCode: number | null;
}

export interface HcEndpointRow {
  socket: string;
  scopeKey: string;
  session: string;
  generation: number;
  registeredAt: number;
  retiredAt: number | null;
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
  /** Endpoint and model of an API account. Its key is in a private file, never in this database. */
  api: CliAccountApi | null;
  /** Non-secret AGY account-pool endpoint. The machine token is device-local. */
  pool?: CliAgyPool | null;
  /** Lead agents may start workers with this account. */
  team: boolean;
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
    const termCols = new Set((this.db.prepare("PRAGMA table_info(terminals)").all() as Row[]).map((c) => String(c.name)));
    const extraTermCols: Array<[string, string]> = [
      ["account_id", "TEXT"],
      ["instance", "TEXT"],
      ["effort", "TEXT"],
      ["launch_id", "TEXT"],
      ["scope_key", "TEXT"],
      ["origin_source", "TEXT"],
      ["pid", "INTEGER"],
      ["process_create_time", "TEXT"],
      ["config_dir", "TEXT"],
    ];
    for (const [name, sqlType] of extraTermCols) {
      if (!termCols.has(name)) {
        this.db.exec(`ALTER TABLE terminals ADD COLUMN ${name} ${sqlType}`);
      }
    }
    const provCols = new Set((this.db.prepare("PRAGMA table_info(launch_provenance)").all() as Row[]).map((c) => String(c.name)));
    if (!provCols.has("provisional_ref")) {
      this.db.exec("ALTER TABLE launch_provenance ADD COLUMN provisional_ref TEXT");
    }
    if (!provCols.has("account_id")) {
      this.db.exec("ALTER TABLE launch_provenance ADD COLUMN account_id TEXT");
    }
    if (!provCols.has("cwd")) {
      this.db.exec("ALTER TABLE launch_provenance ADD COLUMN cwd TEXT NOT NULL DEFAULT ''");
    }
    // Create indexes on migrated columns strictly AFTER ALTER TABLE completes (R2.02).
    this.db.exec("CREATE INDEX IF NOT EXISTS launch_provenance_provisional ON launch_provenance(scope_key, provisional_ref);");
    const hcCols = new Set((this.db.prepare("PRAGMA table_info(hc_endpoints)").all() as Row[]).map((c) => String(c.name)));
    if (!hcCols.has("generation")) {
      this.db.exec("ALTER TABLE hc_endpoints ADD COLUMN generation INTEGER NOT NULL DEFAULT 1");
    }
    const accountCols = new Set((this.db.prepare("PRAGMA table_info(accounts)").all() as Row[]).map((c) => String(c.name)));
    if (!accountCols.has("api_json")) this.db.exec("ALTER TABLE accounts ADD COLUMN api_json TEXT");
    if (!accountCols.has("pool_json")) this.db.exec("ALTER TABLE accounts ADD COLUMN pool_json TEXT");
    if (!accountCols.has("team")) this.db.exec("ALTER TABLE accounts ADD COLUMN team INTEGER NOT NULL DEFAULT 0 CHECK (team IN (0,1))");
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

  /** Durably records unconfirmed `gone` approval closure IDs in SQLite as fallback/mirror to `gone-requests.json` (S2.35). */
  recordPendingGoneRequests(scopeKey: string, ids: readonly string[]): boolean {
    if (this.closed || !scopeKey) return false;
    if (ids.length === 0) return true;
    try {
      const stmt = this.db.prepare(
        "INSERT OR IGNORE INTO pending_gone_requests (scope_key, request_id, recorded_at) VALUES (?, ?, ?)",
      );
      const now = this.clock();
      for (const id of ids) {
        if (typeof id === "string" && id) stmt.run(scopeKey, id, now);
      }
      return true;
    } catch {
      return false;
    }
  }

  /** Lists all unconfirmed `gone` approval closure IDs stored in SQLite for `scopeKey` (S2.35). */
  listPendingGoneRequests(scopeKey: string): string[] {
    if (this.closed || !scopeKey) return [];
    try {
      const rows = this.db
        .prepare("SELECT request_id FROM pending_gone_requests WHERE scope_key = ? ORDER BY recorded_at ASC, request_id ASC")
        .all(scopeKey) as Row[];
      return rows.map((r) => String(r.request_id)).filter(Boolean);
    } catch {
      return [];
    }
  }

  /** Prunes confirmed `gone` approval closure IDs from SQLite after Core confirms `synced` (S2.35). */
  deletePendingGoneRequests(scopeKey: string, confirmedIds: ReadonlySet<string>): void {
    if (this.closed || !scopeKey || confirmedIds.size === 0) return;
    try {
      const stmt = this.db.prepare("DELETE FROM pending_gone_requests WHERE scope_key = ? AND request_id = ?");
      for (const id of confirmedIds) {
        stmt.run(scopeKey, id);
      }
    } catch { /* ignore */ }
  }

  /** True if any open (`ended_at IS NULL`) launched provenance row exists for `(scopeKey, address)` (S2.03). */
  hasOpenProvenanceForAddress(scopeKey: string, address: string): boolean {
    if (this.closed || !scopeKey || !address) return true;
    try {
      const row = this.db
        .prepare(
          "SELECT 1 AS hit FROM launch_provenance WHERE scope_key = ? AND address = ? AND origin_source = 'launched' AND ended_at IS NULL LIMIT 1",
        )
        .get(scopeKey, address) as Row | undefined;
      return Boolean(row);
    } catch {
      return true;
    }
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
  clientMessage(ref: string, clientMessageId: string, text: string): StoredReply | null {
    const row = this.db.prepare("SELECT text,result_json FROM client_messages WHERE ref=? AND client_message_id=?").get(ref, clientMessageId) as Row | undefined;
    if (!row) return null;
    // Reuse the original receipt only for the same Codex outbox payload.
    if (ref.startsWith("codex:") && row.text !== text) return { ok: false, error: { code: "conflict" } };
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

  // -- terminals & launch provenance ----------------------------------------

  /** Persists launch intent BEFORE `herdr-core` spawns a terminal so even pending terminals have ownership provenance. */
  recordLaunchIntent(intent: {
    launchId: string;
    scopeKey: string;
    engine: string;
    nativeId: string;
    accountId?: string | null;
    cwd?: string;
    configDir?: string;
    createdAt?: number;
  }): void {
    this.db
      .prepare(
        `INSERT INTO launch_provenance(launch_id, scope_key, engine, native_id, provisional_ref, account_id, cwd, config_dir, origin_source, created_at)
         VALUES (?, ?, ?, ?, NULL, ?, ?, ?, 'launched', ?)
         ON CONFLICT(launch_id) DO NOTHING`,
      )
      .run(
        intent.launchId,
        intent.scopeKey,
        intent.engine,
        intent.nativeId,
        intent.accountId ?? null,
        intent.cwd ?? "",
        intent.configDir ?? "",
        intent.createdAt ?? this.clock(),
      );
  }

  /** Backfills live terminal details after `herdr-core` returns the spawned terminal. Immutable once address is bound. */
  completeLaunchIntent(update: {
    launchId: string;
    address: string;
    pid?: number | null;
    processCreateTime?: string | null;
    nativeId?: string;
  }): void {
    this.db
      .prepare(
        `UPDATE launch_provenance
         SET address=COALESCE(address, ?),
             pid=COALESCE(pid, ?),
             process_create_time=COALESCE(process_create_time, ?),
             native_id=COALESCE(?, native_id)
         WHERE launch_id=? AND origin_source='launched' AND ended_at IS NULL`,
      )
      .run(update.address, update.pid ?? null, update.processCreateTime ?? null, update.nativeId ?? null, update.launchId);
  }

  setProvisionalRef(launchId: string, provisionalRef: string): void {
    this.db
      .prepare("UPDATE launch_provenance SET provisional_ref=? WHERE launch_id=? AND origin_source='launched'")
      .run(provisionalRef, launchId);
  }

  setProvenanceNativeId(launchId: string, nativeId: string): void {
    this.db
      .prepare("UPDATE launch_provenance SET native_id=? WHERE launch_id=? AND origin_source='launched'")
      .run(nativeId, launchId);
  }

  markLaunchEnded(launchId: string, endedAt = this.clock()): void {
    this.db.prepare("UPDATE launch_provenance SET ended_at=COALESCE(ended_at, ?) WHERE launch_id=?").run(endedAt, launchId);
  }

  provenanceByLaunchId(launchId: string): LaunchProvenance | null {
    const row = this.db.prepare("SELECT * FROM launch_provenance WHERE launch_id=?").get(launchId) as Row | undefined;
    return row ? toProvenance(row) : null;
  }

  /** Looks up the latest OPEN launched provenance for `address` strictly within `scopeKey`. */
  provenanceByAddress(address: string, scopeKey?: string): LaunchProvenance | null {
    const row = scopeKey
      ? (this.db
          .prepare(
            "SELECT * FROM launch_provenance WHERE scope_key=? AND address=? AND origin_source='launched' AND ended_at IS NULL ORDER BY created_at DESC LIMIT 1",
          )
          .get(scopeKey, address) as Row | undefined)
      : (this.db
          .prepare(
            "SELECT * FROM launch_provenance WHERE address=? AND origin_source='launched' AND ended_at IS NULL ORDER BY created_at DESC LIMIT 1",
          )
          .get(address) as Row | undefined);
    return row ? toProvenance(row) : null;
  }

  provenanceByProvisionalRef(provisionalRef: string, scopeKey: string): LaunchProvenance | null {
    const row = this.db
      .prepare(
        "SELECT * FROM launch_provenance WHERE scope_key=? AND provisional_ref=? AND origin_source='launched' ORDER BY created_at DESC LIMIT 1",
      )
      .get(scopeKey, provisionalRef) as Row | undefined;
    return row ? toProvenance(row) : null;
  }

  openProvenanceForScope(scopeKey: string): LaunchProvenance[] {
    return (
      this.db
        .prepare("SELECT * FROM launch_provenance WHERE scope_key=? AND origin_source='launched' AND ended_at IS NULL ORDER BY created_at")
        .all(scopeKey) as Row[]
    ).map(toProvenance);
  }

  /** Records a scanned/observed terminal without ever creating or modifying `launched` ownership metadata. */
  upsertScannedTerminal(row: {
    address: string;
    engine: string;
    nativeId: string;
    cwd: string;
    pid?: number | null;
    createdAt?: number;
  }): void {
    this.db
      .prepare(
        `INSERT INTO terminals(address, engine, native_id, cwd, account_id, launch_id, scope_key, origin_source, pid, process_create_time, config_dir, created_at)
         VALUES (?, ?, ?, ?, NULL, NULL, NULL, 'scanned', ?, NULL, NULL, ?)
         ON CONFLICT(address) DO UPDATE SET
           engine=CASE WHEN terminals.origin_source='launched' THEN terminals.engine ELSE excluded.engine END,
           native_id=CASE WHEN terminals.origin_source='launched' THEN terminals.native_id ELSE excluded.native_id END,
           cwd=CASE WHEN terminals.origin_source='launched' THEN terminals.cwd ELSE excluded.cwd END,
           ended_at=CASE WHEN terminals.origin_source='launched' THEN terminals.ended_at ELSE NULL END`,
      )
      .run(row.address, row.engine, row.nativeId, row.cwd, row.pid ?? null, row.createdAt ?? this.clock());
  }

  /**
   * Records a terminal row. Never upgrades an existing `scanned` or legacy row into `launched`,
   * and NEVER overwrites another launch/scope's open row when `address` collides (P1.02).
   * Authoritative launch provenance lives immutably in `launch_provenance` keyed by `launch_id`.
   */
  upsertTerminal(row: {
    address: string;
    engine: string;
    nativeId: string;
    cwd: string;
    accountId?: string | null;
    instance?: string | null;
    effort?: string | null;
    launchId?: string | null;
    scopeKey?: string | null;
    originSource?: TerminalOriginSource | null;
    pid?: number | null;
    processCreateTime?: string | null;
    configDir?: string | null;
    createdAt?: number;
  }): void {
    const isLaunched = row.originSource === "launched" && Boolean(row.launchId) && Boolean(row.scopeKey);
    const originSource = isLaunched ? "launched" : (row.originSource === "scanned" ? "scanned" : null);
    this.db
      .prepare(
        `INSERT INTO terminals(address, engine, native_id, cwd, account_id, instance, effort, launch_id, scope_key, origin_source, pid, process_create_time, config_dir, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(address) DO UPDATE SET
           engine=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.engine
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.engine
             ELSE excluded.engine
           END,
           native_id=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.native_id
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.native_id
             ELSE excluded.native_id
           END,
           cwd=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.cwd
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.cwd
             ELSE excluded.cwd
           END,
           account_id=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.account_id
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.account_id
             ELSE COALESCE(excluded.account_id, terminals.account_id)
           END,
           instance=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.instance
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.instance
             ELSE excluded.instance
           END,
           effort=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.effort
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.effort
             ELSE excluded.effort
           END,
           ended_at=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.ended_at
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.ended_at
             ELSE NULL
           END,
           exit_code=CASE
             WHEN terminals.origin_source='launched' AND (excluded.origin_source!='launched' OR terminals.launch_id!=excluded.launch_id OR terminals.scope_key!=excluded.scope_key)
               THEN terminals.exit_code
             WHEN (terminals.origin_source IS NULL OR terminals.origin_source='scanned') AND excluded.origin_source='launched'
               THEN terminals.exit_code
             ELSE NULL
           END`,
      )
      .run(
        row.address,
        row.engine,
        row.nativeId,
        row.cwd,
        row.accountId ?? null,
        row.instance ?? null,
        row.effort ?? null,
        isLaunched ? row.launchId! : null,
        isLaunched ? row.scopeKey! : null,
        originSource,
        row.pid ?? null,
        row.processCreateTime ?? null,
        row.configDir ?? null,
        row.createdAt ?? this.clock(),
      );
  }

  setTerminalEffort(address: string, instance: string, effort: string | undefined): void {
    this.db.prepare("UPDATE terminals SET effort=? WHERE address=? AND instance=? AND ended_at IS NULL").run(effort ?? null, address, instance);
  }

  // -- herdr-core endpoint registry (scoped cleanup, no global pipe sweep) --

  registerHcEndpoint(socket: string, scopeKey: string, session: string): number {
    const row = this.db
      .prepare(
        `INSERT INTO hc_endpoints(socket, scope_key, session, generation, registered_at, retired_at)
         VALUES (?, ?, ?, 1, ?, NULL)
         ON CONFLICT(socket) DO UPDATE SET
           scope_key=excluded.scope_key,
           session=excluded.session,
           generation=hc_endpoints.generation + 1,
           registered_at=excluded.registered_at,
           retired_at=NULL
         RETURNING generation`,
      )
      .get(socket, scopeKey, session, this.clock()) as Row;
    return Number(row.generation);
  }

  registeredHcEndpoints(scopeKey?: string): HcEndpointRow[] {
    const rows = scopeKey
      ? (this.db
          .prepare("SELECT * FROM hc_endpoints WHERE scope_key=? AND retired_at IS NULL ORDER BY registered_at")
          .all(scopeKey) as Row[])
      : (this.db
          .prepare("SELECT * FROM hc_endpoints WHERE retired_at IS NULL ORDER BY registered_at")
          .all() as Row[]);
    return rows.map(toHcEndpoint);
  }

  retireHcEndpoint(socket: string, expectedGeneration?: number): void {
    if (expectedGeneration !== undefined) {
      this.db
        .prepare("UPDATE hc_endpoints SET retired_at=COALESCE(retired_at, ?) WHERE socket=? AND generation=?")
        .run(this.clock(), socket, expectedGeneration);
      return;
    }
    this.db.prepare("UPDATE hc_endpoints SET retired_at=COALESCE(retired_at, ?) WHERE socket=?").run(this.clock(), socket);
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
    api?: CliAccountApi | null;
    pool?: CliAgyPool | null;
    team?: boolean;
  }): StoredAccountRow {
    const at = this.clock();
    const existing = this.getAccount(row.id);
    if (existing) {
      this.db
        .prepare(
          `UPDATE accounts SET name=?, shared_home=?, main_dir=?, config_dir=?, api_json=?, pool_json=?, team=?, updated_at=? WHERE id=?`,
        )
        .run(
          row.name,
          existing.builtIn ? (existing.sharedHome ? 1 : 0) : (row.sharedHome ? 1 : 0),
          existing.builtIn ? existing.mainDir : (row.mainDir ?? ""),
          existing.builtIn ? existing.configDir : (row.configDir ?? ""),
          row.api ? JSON.stringify(row.api) : null,
          row.pool ? JSON.stringify(row.pool) : null,
          row.team ? 1 : 0,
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
          `INSERT INTO accounts(id, engine, name, built_in, is_default, shared_home, main_dir, config_dir, api_json, pool_json, team, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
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
          row.api ? JSON.stringify(row.api) : null,
          row.pool ? JSON.stringify(row.pool) : null,
          row.team ? 1 : 0,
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

  /** A Codex terminal learns its session id once the rollout shows up. Strictly scoped by `launchId` / `scopeKey` when provided (P1.02). */
  setNativeId(address: string, nativeId: string, scope?: { launchId?: string | null; scopeKey?: string }): void {
    if (scope?.launchId) {
      if (scope.scopeKey) {
        this.db
          .prepare("UPDATE terminals SET native_id=? WHERE address=? AND launch_id=? AND scope_key=?")
          .run(nativeId, address, scope.launchId, scope.scopeKey);
        this.db
          .prepare("UPDATE launch_provenance SET native_id=? WHERE launch_id=? AND scope_key=? AND ended_at IS NULL")
          .run(nativeId, scope.launchId, scope.scopeKey);
      } else {
        this.db.prepare("UPDATE terminals SET native_id=? WHERE address=? AND launch_id=?").run(nativeId, address, scope.launchId);
        this.db.prepare("UPDATE launch_provenance SET native_id=? WHERE launch_id=? AND ended_at IS NULL").run(nativeId, scope.launchId);
      }
      return;
    }
    if (scope?.scopeKey) {
      this.db.prepare("UPDATE terminals SET native_id=? WHERE address=? AND scope_key=?").run(nativeId, address, scope.scopeKey);
      this.db
        .prepare("UPDATE launch_provenance SET native_id=? WHERE scope_key=? AND address=? AND ended_at IS NULL")
        .run(nativeId, scope.scopeKey, address);
      return;
    }
    this.db.prepare("UPDATE terminals SET native_id=? WHERE address=?").run(nativeId, address);
  }

  endTerminal(address: string, exitCode?: number | null, scope?: { launchId?: string | null; scopeKey?: string }): void {
    const at = this.clock();
    if (scope?.launchId) {
      if (scope.scopeKey) {
        this.db
          .prepare("UPDATE terminals SET ended_at=COALESCE(ended_at, ?), exit_code=COALESCE(?, exit_code) WHERE address=? AND launch_id=? AND scope_key=?")
          .run(at, exitCode ?? null, address, scope.launchId, scope.scopeKey);
        this.db
          .prepare("UPDATE launch_provenance SET ended_at=COALESCE(ended_at, ?) WHERE launch_id=? AND scope_key=? AND ended_at IS NULL")
          .run(at, scope.launchId, scope.scopeKey);
      } else {
        this.db
          .prepare("UPDATE terminals SET ended_at=COALESCE(ended_at, ?), exit_code=COALESCE(?, exit_code) WHERE address=? AND launch_id=?")
          .run(at, exitCode ?? null, address, scope.launchId);
        this.db
          .prepare("UPDATE launch_provenance SET ended_at=COALESCE(ended_at, ?) WHERE launch_id=? AND ended_at IS NULL")
          .run(at, scope.launchId);
      }
      return;
    }
    // NEVER batch-close `launch_provenance` rows by address without a verified `launchId` (P1.01):
    // doing so could close an older open launch whose descendants are still alive when a scanned row disappears.
    if (scope?.scopeKey) {
      this.db
        .prepare("UPDATE terminals SET ended_at=COALESCE(ended_at, ?), exit_code=COALESCE(?, exit_code) WHERE address=? AND scope_key=? AND launch_id IS NULL")
        .run(at, exitCode ?? null, address, scope.scopeKey);
      return;
    }
    this.db
      .prepare("UPDATE terminals SET ended_at=COALESCE(ended_at, ?), exit_code=COALESCE(?, exit_code) WHERE address=? AND launch_id IS NULL")
      .run(at, exitCode ?? null, address);
  }

  /**
   * Acquires a kernel-serialized cross-process endpoint lock via SQLite `BEGIN IMMEDIATE` (P1.04 / R6.01).
   * If a holder or reclaimer crashes mid-transaction, SQLite rolls back automatically on OS handle close;
   * if a holder dies while owning the lock, the next caller atomically replaces the row inside `BEGIN IMMEDIATE`.
   */
  tryAcquireEndpointLock(
    socket: string,
    ownerPid: number,
    ownerToken: string,
    isOwnerAlive: (pid: number) => boolean,
  ): boolean {
    if (this.closed) return false;
    const key = socket.toLowerCase();
    const at = this.clock();
    let inTx = false;
    try {
      this.db.exec("BEGIN IMMEDIATE");
      inTx = true;
      const existing = this.db
        .prepare("SELECT owner_pid, owner_token FROM hc_endpoint_locks WHERE socket=?")
        .get(key) as Row | undefined;
      if (!existing) {
        this.db
          .prepare("INSERT INTO hc_endpoint_locks (socket, owner_pid, owner_token, acquired_at) VALUES (?,?,?,?)")
          .run(key, ownerPid, ownerToken, at);
        this.db.exec("COMMIT");
        inTx = false;
        return true;
      }
      const heldPid = Number(existing.owner_pid);
      const heldToken = String(existing.owner_token ?? "");
      // Same-process distinct bridge instance (`heldPid === ownerPid`) OR live external PID keeps lock held.
      const alive = heldPid === ownerPid || (Number.isInteger(heldPid) && heldPid > 1 && isOwnerAlive(heldPid));
      if (alive) {
        this.db.exec("ROLLBACK");
        inTx = false;
        return false;
      }
      // Confirmed dead owner PID: atomically take over inside the serialized write transaction.
      const updated = this.db
        .prepare("UPDATE hc_endpoint_locks SET owner_pid=?, owner_token=?, acquired_at=? WHERE socket=? AND owner_pid=? AND owner_token=?")
        .run(ownerPid, ownerToken, at, key, heldPid, heldToken);
      this.db.exec("COMMIT");
      inTx = false;
      return Number(updated.changes) === 1;
    } catch {
      if (inTx) {
        try {
          this.db.exec("ROLLBACK");
        } catch {
          // ignore
        }
      }
      return false;
    }
  }

  releaseEndpointLock(socket: string, ownerPid: number, ownerToken: string): boolean {
    if (this.closed) return true;
    const key = socket.toLowerCase();
    try {
      this.db
        .prepare("DELETE FROM hc_endpoint_locks WHERE socket=? AND owner_pid=? AND owner_token=?")
        .run(key, ownerPid, ownerToken);
      return true;
    } catch {
      return false;
    }
  }

  terminal(address: string): TerminalRow | null {
    const row = this.db.prepare("SELECT * FROM terminals WHERE address=?").get(address) as Row | undefined;
    return row ? toTerminal(row) : null;
  }

  openTerminals(scopeKey?: string): TerminalRow[] {
    if (scopeKey) {
      return (
        this.db
          .prepare("SELECT * FROM terminals WHERE ended_at IS NULL AND scope_key=? ORDER BY created_at")
          .all(scopeKey) as Row[]
      ).map(toTerminal);
    }
    return (this.db.prepare("SELECT * FROM terminals WHERE ended_at IS NULL ORDER BY created_at").all() as Row[]).map(toTerminal);
  }

  // -- scan files -----------------------------------------------------------

  isArchived(ref: string): boolean {
    return !!this.db.prepare("SELECT 1 FROM archived_sessions WHERE ref=?").get(ref);
  }

  setArchived(ref: string, archived: boolean): void {
    this.db.prepare(archived ? "INSERT OR IGNORE INTO archived_sessions(ref) VALUES (?)" : "DELETE FROM archived_sessions WHERE ref=?").run(ref);
  }

  /** A bounded scan hint only. Native files remain authoritative for archive
   * state, and Core independently verifies worker ownership on every action. */
  workerArchiveHints(scope: string): Set<CliSessionRef> {
    const rows = this.db.prepare("SELECT ref FROM worker_archive_hints WHERE scope_key=? ORDER BY rowid DESC LIMIT ?")
      .all(scope, MAX_SESSIONS);
    return new Set(rows.map(row => String(row.ref) as CliSessionRef));
  }

  hintWorkerArchive(scope: string, ref: CliSessionRef, retain: boolean): void {
    if (retain) {
      this.db.prepare("INSERT OR REPLACE INTO worker_archive_hints(scope_key,ref) VALUES(?,?)").run(scope, ref);
      this.db.prepare(`DELETE FROM worker_archive_hints WHERE rowid IN (
        SELECT rowid FROM worker_archive_hints WHERE scope_key=? ORDER BY rowid DESC LIMIT -1 OFFSET ?
      )`).run(scope, MAX_SESSIONS);
    } else {
      this.db.prepare("DELETE FROM worker_archive_hints WHERE scope_key=? AND ref=?").run(scope, ref);
    }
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
  const origin = row.origin_source === "launched" || row.origin_source === "scanned" ? row.origin_source : null;
  return {
    address: String(row.address),
    engine: String(row.engine),
    nativeId: String(row.native_id),
    cwd: String(row.cwd),
    accountId: row.account_id === null || row.account_id === undefined ? null : String(row.account_id),
    ...(typeof row.instance === "string" ? { instance: row.instance } : {}),
    ...(typeof row.effort === "string" ? { effort: row.effort } : {}),
    launchId: row.launch_id === null || row.launch_id === undefined ? null : String(row.launch_id),
    scopeKey: row.scope_key === null || row.scope_key === undefined ? null : String(row.scope_key),
    originSource: origin,
    pid: row.pid === null || row.pid === undefined ? null : Number(row.pid),
    processCreateTime: row.process_create_time === null || row.process_create_time === undefined ? null : String(row.process_create_time),
    configDir: row.config_dir === null || row.config_dir === undefined ? null : String(row.config_dir),
    createdAt: Number(row.created_at),
    endedAt: row.ended_at === null || row.ended_at === undefined ? null : Number(row.ended_at),
    exitCode: row.exit_code === null || row.exit_code === undefined ? null : Number(row.exit_code),
  };
}

function toProvenance(row: Row): LaunchProvenance {
  return {
    launchId: String(row.launch_id),
    scopeKey: String(row.scope_key),
    engine: String(row.engine),
    nativeId: String(row.native_id),
    provisionalRef: row.provisional_ref === null || row.provisional_ref === undefined ? null : String(row.provisional_ref),
    accountId: row.account_id === null || row.account_id === undefined ? null : String(row.account_id),
    cwd: typeof row.cwd === "string" ? row.cwd : "",
    configDir: String(row.config_dir ?? ""),
    originSource: row.origin_source === "launched" ? "launched" : "scanned",
    address: row.address === null || row.address === undefined ? null : String(row.address),
    pid: row.pid === null || row.pid === undefined ? null : Number(row.pid),
    processCreateTime: row.process_create_time === null || row.process_create_time === undefined ? null : String(row.process_create_time),
    createdAt: Number(row.created_at),
    endedAt: row.ended_at === null || row.ended_at === undefined ? null : Number(row.ended_at),
  };
}

function toHcEndpoint(row: Row): HcEndpointRow {
  return {
    socket: String(row.socket),
    scopeKey: String(row.scope_key),
    session: String(row.session),
    generation: Number(row.generation ?? 1),
    registeredAt: Number(row.registered_at),
    retiredAt: row.retired_at === null || row.retired_at === undefined ? null : Number(row.retired_at),
  };
}

function parseStoredApiJson(raw: unknown): CliAccountApi | null {
  if (typeof raw !== "string" || !raw) return null;
  try {
    return parseCliAccountApi(JSON.parse(raw));
  } catch {
    return null;
  }
}

function parseStoredPoolJson(raw: unknown): CliAgyPool | null {
  if (typeof raw !== "string" || !raw) return null;
  try { return parseCliAgyPool(JSON.parse(raw)); } catch { return null; }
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
    api: parseStoredApiJson(row.api_json),
    pool: parseStoredPoolJson(row.pool_json),
    team: Number(row.team) === 1,
    createdAt: Number(row.created_at),
    updatedAt: Number(row.updated_at),
  };
}
