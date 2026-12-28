import type { DatabaseSync } from "node:sqlite";
import {
  assertCdcSelection,
  type CdcDatabases,
  type CdcSelection,
  type CdcSource,
  type CdcWatermark,
} from "./types.ts";

export type CdcState = "active" | "overflow" | "paused";

export type CdcErrorCode =
  | "invalid_selection"
  | "invalid_watermark"
  | "not_installed"
  | "binding_conflict"
  | "half_installed"
  | "not_active"
  | "schema_drift"
  | "trigger_mismatch"
  | "corrupt_state"
  | "sequence_gap"
  | "cursor_out_of_range";

/**
 * Domain error for Node SQLite CDC capture operations.
 * Messages intentionally omit file paths, SQL text, table/column names,
 * primary keys, credentials, and business payloads.
 */
export class CdcCaptureError extends Error {
  readonly code: CdcErrorCode;

  constructor(code: CdcErrorCode, message: string) {
    super(message);
    this.name = "CdcCaptureError";
    this.code = code;
  }
}

const META_TABLE = "__nex_cdc_meta";
const EVENTS_TABLE = "__nex_cdc_events";
const CDC_PREFIX = "__nex_cdc_";
const SQLITE_PREFIX = "sqlite_";
const WORKSPACE_KEY_RE = /^[0-9a-f]{64}$/;
const GENERATION_RE = /^[0-9a-f]{32}$/;
const MAX_EVENTS_MIN = 1;
const MAX_EVENTS_MAX = 1_000_000;

const META_COLUMNS = [
  "id",
  "version",
  "source",
  "workspace_key",
  "generation",
  "schema_version",
  "head",
  "floor",
  "max_events",
  "state",
] as const;

const EVENTS_COLUMNS = [
  "seq",
  "table_name",
  "op",
  "old_rowid",
  "new_rowid",
  "at_ms",
] as const;

const CREATE_META_SQL = `CREATE TABLE ${META_TABLE} (
  id INTEGER PRIMARY KEY CHECK(id = 1),
  version INTEGER NOT NULL CHECK(version = 1),
  source TEXT NOT NULL CHECK(source IN ('core', 'runtime')),
  workspace_key TEXT NOT NULL CHECK(length(workspace_key) = 64),
  generation TEXT NOT NULL CHECK(length(generation) = 32),
  schema_version INTEGER NOT NULL CHECK(schema_version >= 0),
  head INTEGER NOT NULL CHECK(head >= 0),
  floor INTEGER NOT NULL CHECK(floor >= 0 AND floor <= head),
  max_events INTEGER NOT NULL CHECK(max_events >= ${MAX_EVENTS_MIN} AND max_events <= ${MAX_EVENTS_MAX}),
  state TEXT NOT NULL CHECK(state IN ('active', 'overflow', 'paused'))
) STRICT`;

const CREATE_EVENTS_SQL = `CREATE TABLE ${EVENTS_TABLE} (
  seq INTEGER PRIMARY KEY,
  table_name TEXT NOT NULL,
  op TEXT NOT NULL CHECK(op IN ('I', 'U', 'D')),
  old_rowid INTEGER,
  new_rowid INTEGER,
  at_ms INTEGER NOT NULL
) STRICT`;

interface MetaRow {
  id: number;
  version: number;
  source: CdcSource;
  workspace_key: string;
  generation: string;
  schema_version: number;
  head: number;
  floor: number;
  max_events: number;
  state: CdcState;
}

interface UserTableInfo {
  name: string;
  hasSafeRowid: boolean;
}

interface ExpectedTrigger {
  name: string;
  tableName: string;
  sql: string;
  normalizedSql: string;
}

type SingleDbInspection =
  | { kind: "absent" }
  | { kind: "corrupt"; bindingWorkspaceKey: string | null; bindingSource: string | null }
  | {
      kind: "present";
      meta: MetaRow;
      currentSchemaVersion: number;
      schemaVersionOk: boolean;
      triggersOk: boolean;
      eventsOk: boolean;
    };

function toSafeInt(value: unknown): number | null {
  if (typeof value === "number") {
    return Number.isSafeInteger(value) ? value : null;
  }
  if (typeof value === "bigint") {
    const num = Number(value);
    return Number.isSafeInteger(num) && BigInt(num) === value ? num : null;
  }
  return null;
}

function quoteIdent(identifier: string): string {
  return `"${identifier.replace(/"/g, '""')}"`;
}

function quoteSqlString(literal: string): string {
  return `'${literal.replace(/'/g, "''")}'`;
}

function normalizeSql(sql: string): string {
  return sql.replace(/\s+/g, " ").replace(/;\s*$/, "").trim();
}

function validateSelection(selection: CdcSelection): void {
  try {
    assertCdcSelection(selection);
  } catch {
    throw new CdcCaptureError("invalid_selection", "Invalid CDC capture selection");
  }
}

function validateWatermark(watermark: CdcWatermark): void {
  if (
    !watermark ||
    typeof watermark !== "object" ||
    (watermark.source !== "core" && watermark.source !== "runtime") ||
    typeof watermark.workspace_key !== "string" ||
    !WORKSPACE_KEY_RE.test(watermark.workspace_key) ||
    typeof watermark.generation !== "string" ||
    !GENERATION_RE.test(watermark.generation) ||
    !Number.isSafeInteger(watermark.schema_version) ||
    watermark.schema_version < 0 ||
    !Number.isSafeInteger(watermark.seq) ||
    watermark.seq < 0
  ) {
    throw new CdcCaptureError("invalid_watermark", "Invalid CDC capture watermark");
  }
}

function mainDbFilePath(db: DatabaseSync): string {
  const rows = db.prepare("PRAGMA database_list").all() as Array<Record<string, unknown>>;
  const main = rows.find((row) => row.name === "main");
  return typeof main?.file === "string" ? main.file : "";
}

function assertDistinctDatabases(dbs: CdcDatabases): void {
  if (!dbs || typeof dbs !== "object" || !dbs.core || !dbs.runtime) {
    throw new CdcCaptureError("binding_conflict", "Core and runtime databases are required");
  }
  if (dbs.core === dbs.runtime) {
    throw new CdcCaptureError("binding_conflict", "Core and runtime databases must be distinct");
  }
  const coreFile = mainDbFilePath(dbs.core);
  const runtimeFile = mainDbFilePath(dbs.runtime);
  if (coreFile.length > 0 && coreFile !== ":memory:" && coreFile === runtimeFile) {
    throw new CdcCaptureError("binding_conflict", "Core and runtime databases must be distinct");
  }
}

function withReadTx<T>(db: DatabaseSync, work: () => T): T {
  if (db.isTransaction) {
    return work();
  }
  db.exec("BEGIN DEFERRED");
  try {
    const result = work();
    db.exec("COMMIT");
    return result;
  } catch (err) {
    if (db.isTransaction) {
      try {
        db.exec("ROLLBACK");
      } catch {
        // Preserve original error.
      }
    }
    throw err;
  }
}

let savepointCounter = 0;

function withWriteTx<T>(db: DatabaseSync, work: () => T): T {
  if (db.isTransaction) {
    const sp = `__nex_cdc_sp_${++savepointCounter}`;
    db.exec(`SAVEPOINT ${sp}`);
    try {
      const result = work();
      db.exec(`RELEASE SAVEPOINT ${sp}`);
      return result;
    } catch (err) {
      try {
        db.exec(`ROLLBACK TO SAVEPOINT ${sp}`);
        db.exec(`RELEASE SAVEPOINT ${sp}`);
      } catch {
        // Preserve original error.
      }
      throw err;
    }
  }
  db.exec("BEGIN IMMEDIATE");
  try {
    const result = work();
    db.exec("COMMIT");
    return result;
  } catch (err) {
    if (db.isTransaction) {
      try {
        db.exec("ROLLBACK");
      } catch {
        // Preserve original error.
      }
    }
    throw err;
  }
}

function readSchemaVersion(db: DatabaseSync): number {
  const row = db.prepare("PRAGMA main.schema_version").get() as Record<string, unknown> | undefined;
  const version = toSafeInt(row?.schema_version);
  if (version === null || version < 0) {
    throw new CdcCaptureError("corrupt_state", "Unable to read SQLite schema version");
  }
  return version;
}

function tableHasShadowedRowid(db: DatabaseSync, tableName: string): boolean {
  const cols = db
    .prepare(`PRAGMA main.table_xinfo(${quoteIdent(tableName)})`)
    .all() as Array<Record<string, unknown>>;
  for (const col of cols) {
    if (typeof col.name === "string" && col.name.toLowerCase() === "rowid") {
      return true;
    }
  }
  return false;
}

/**
 * Discovers ordinary user tables in `main` using `PRAGMA main.table_list`
 * (`type = 'table'`), excluding `sqlite_` and `__nex_cdc_` prefixes, virtual
 * tables, and shadow tables.
 */
function discoverUserTables(db: DatabaseSync): UserTableInfo[] {
  const rows = db.prepare("PRAGMA main.table_list").all() as Array<Record<string, unknown>>;
  const tables: UserTableInfo[] = [];
  for (const row of rows) {
    if (row.schema !== "main" || row.type !== "table" || typeof row.name !== "string") {
      continue;
    }
    const name = row.name;
    if (
      name.toLowerCase().startsWith(SQLITE_PREFIX) ||
      name.startsWith(CDC_PREFIX)
    ) {
      continue;
    }
    const withoutRowid = toSafeInt(row.wr) === 1;
    const hasSafeRowid = !withoutRowid && !tableHasShadowedRowid(db, name);
    tables.push({ name, hasSafeRowid });
  }
  tables.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  return tables;
}

function buildTriggerSql(
  table: UserTableInfo,
  op: "I" | "U" | "D",
): ExpectedTrigger {
  const prefix = op === "I" ? "__nex_cdc_i_" : op === "U" ? "__nex_cdc_u_" : "__nex_cdc_d_";
  const event = op === "I" ? "INSERT" : op === "U" ? "UPDATE" : "DELETE";
  const oldRowid = table.hasSafeRowid && (op === "U" || op === "D") ? "OLD.rowid" : "NULL";
  const newRowid = table.hasSafeRowid && (op === "I" || op === "U") ? "NEW.rowid" : "NULL";
  const name = `${prefix}${table.name}`;
  const sql = `CREATE TRIGGER ${quoteIdent(name)} AFTER ${event} ON ${quoteIdent(table.name)} BEGIN
  UPDATE ${META_TABLE}
    SET state = 'overflow'
    WHERE id = 1 AND state = 'active' AND (head - floor) >= max_events;
  UPDATE ${META_TABLE}
    SET head = head + 1
    WHERE id = 1 AND state = 'active' AND (head - floor) < max_events;
  INSERT INTO ${EVENTS_TABLE}(seq, table_name, op, old_rowid, new_rowid, at_ms)
    SELECT head, ${quoteSqlString(table.name)}, '${op}', ${oldRowid}, ${newRowid}, CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
    FROM ${META_TABLE}
    WHERE id = 1 AND state = 'active';
END`;
  return {
    name,
    tableName: table.name,
    sql,
    normalizedSql: normalizeSql(sql),
  };
}

function buildExpectedTriggers(tables: readonly UserTableInfo[]): ExpectedTrigger[] {
  const triggers: ExpectedTrigger[] = [];
  for (const table of tables) {
    triggers.push(buildTriggerSql(table, "I"));
    triggers.push(buildTriggerSql(table, "U"));
    triggers.push(buildTriggerSql(table, "D"));
  }
  return triggers;
}

function hasExpectedTableLayout(
  db: DatabaseSync,
  tableName: string,
  expectedColumns: readonly string[],
): boolean {
  const listRows = db.prepare("PRAGMA main.table_list").all() as Array<Record<string, unknown>>;
  const entry = listRows.find(
    (row) => row.schema === "main" && row.type === "table" && row.name === tableName,
  );
  if (!entry || toSafeInt(entry.strict) !== 1) {
    return false;
  }
  const cols = db
    .prepare(`PRAGMA main.table_info(${quoteIdent(tableName)})`)
    .all() as Array<Record<string, unknown>>;
  if (cols.length !== expectedColumns.length) {
    return false;
  }
  for (let i = 0; i < expectedColumns.length; i++) {
    if (cols[i]?.name !== expectedColumns[i]) {
      return false;
    }
  }
  return true;
}

function parseMetaRow(row: Record<string, unknown>): MetaRow | null {
  const id = toSafeInt(row.id);
  const version = toSafeInt(row.version);
  const source = row.source;
  const workspace_key = row.workspace_key;
  const generation = row.generation;
  const schema_version = toSafeInt(row.schema_version);
  const head = toSafeInt(row.head);
  const floor = toSafeInt(row.floor);
  const max_events = toSafeInt(row.max_events);
  const state = row.state;

  if (
    id !== 1 ||
    version !== 1 ||
    (source !== "core" && source !== "runtime") ||
    typeof workspace_key !== "string" ||
    !WORKSPACE_KEY_RE.test(workspace_key) ||
    typeof generation !== "string" ||
    !GENERATION_RE.test(generation) ||
    schema_version === null ||
    schema_version < 0 ||
    head === null ||
    head < 0 ||
    floor === null ||
    floor < 0 ||
    floor > head ||
    max_events === null ||
    max_events < MAX_EVENTS_MIN ||
    max_events > MAX_EVENTS_MAX ||
    (state !== "active" && state !== "overflow" && state !== "paused")
  ) {
    return null;
  }

  return {
    id,
    version,
    source,
    workspace_key,
    generation,
    schema_version,
    head,
    floor,
    max_events,
    state,
  };
}

function verifyTriggersMatch(db: DatabaseSync, tables: readonly UserTableInfo[]): boolean {
  const expected = buildExpectedTriggers(tables);
  const actualRows = db
    .prepare(
      "SELECT name, tbl_name, sql FROM main.sqlite_master WHERE type = 'trigger' AND name GLOB '__nex_cdc_*'",
    )
    .all() as Array<Record<string, unknown>>;

  if (actualRows.length !== expected.length) {
    return false;
  }
  const actualByName = new Map<string, { tblName: string; normalizedSql: string }>();
  for (const row of actualRows) {
    if (
      typeof row.name !== "string" ||
      typeof row.tbl_name !== "string" ||
      typeof row.sql !== "string"
    ) {
      return false;
    }
    actualByName.set(row.name, {
      tblName: row.tbl_name,
      normalizedSql: normalizeSql(row.sql),
    });
  }

  for (const exp of expected) {
    const actual = actualByName.get(exp.name);
    if (!actual || actual.tblName !== exp.tableName || actual.normalizedSql !== exp.normalizedSql) {
      return false;
    }
  }
  return true;
}

function verifyEventsContiguous(db: DatabaseSync, floor: number, head: number): boolean {
  // INTEGER PRIMARY KEY makes count and the two endpoints sufficient. Separate
  // subqueries let SQLite count pages and seek endpoints, not decode each row.
  const range = db.prepare(
    `SELECT (SELECT count(*) FROM ${EVENTS_TABLE}) AS cnt,
            (SELECT min(seq) FROM ${EVENTS_TABLE}) AS min_seq,
            (SELECT max(seq) FROM ${EVENTS_TABLE}) AS max_seq`,
  ).get() as Record<string, unknown> | undefined;
  return toSafeInt(range?.cnt) === head - floor
    && (head === floor || (toSafeInt(range?.min_seq) === floor + 1 && toSafeInt(range?.max_seq) === head));
}

function tryReadRawBinding(
  db: DatabaseSync,
): { workspaceKey: string | null; source: string | null } {
  try {
    const row = db
      .prepare(`SELECT workspace_key, source FROM ${META_TABLE} WHERE id = 1`)
      .get() as Record<string, unknown> | undefined;
    return {
      workspaceKey: typeof row?.workspace_key === "string" ? row.workspace_key : null,
      source: typeof row?.source === "string" ? row.source : null,
    };
  } catch {
    return { workspaceKey: null, source: null };
  }
}

function inspectSingleDb(db: DatabaseSync): SingleDbInspection {
  const objects = db
    .prepare(
      "SELECT name, type FROM main.sqlite_master WHERE lower(name) IN ('__nex_cdc_meta', '__nex_cdc_events') OR (type = 'trigger' AND name GLOB '__nex_cdc_*')",
    )
    .all() as Array<Record<string, unknown>>;

  if (objects.length === 0) {
    return { kind: "absent" };
  }

  const hasMetaTable = objects.some((o) => o.type === "table" && o.name === META_TABLE);
  const hasEventsTable = objects.some((o) => o.type === "table" && o.name === EVENTS_TABLE);
  if (!hasMetaTable || !hasEventsTable) {
    const binding = hasMetaTable ? tryReadRawBinding(db) : { workspaceKey: null, source: null };
    return {
      kind: "corrupt",
      bindingWorkspaceKey: binding.workspaceKey,
      bindingSource: binding.source,
    };
  }

  if (
    !hasExpectedTableLayout(db, META_TABLE, META_COLUMNS) ||
    !hasExpectedTableLayout(db, EVENTS_TABLE, EVENTS_COLUMNS)
  ) {
    const binding = tryReadRawBinding(db);
    return {
      kind: "corrupt",
      bindingWorkspaceKey: binding.workspaceKey,
      bindingSource: binding.source,
    };
  }

  const metaRows = db.prepare(`SELECT * FROM ${META_TABLE}`).all() as Array<
    Record<string, unknown>
  >;
  if (metaRows.length !== 1) {
    const binding = tryReadRawBinding(db);
    return {
      kind: "corrupt",
      bindingWorkspaceKey: binding.workspaceKey,
      bindingSource: binding.source,
    };
  }

  const meta = parseMetaRow(metaRows[0]);
  if (!meta) {
    const binding = tryReadRawBinding(db);
    return {
      kind: "corrupt",
      bindingWorkspaceKey: binding.workspaceKey,
      bindingSource: binding.source,
    };
  }

  const currentSchemaVersion = readSchemaVersion(db);
  const tables = discoverUserTables(db);
  const triggersOk = verifyTriggersMatch(db, tables);
  const eventsOk = verifyEventsContiguous(db, meta.floor, meta.head);

  return {
    kind: "present",
    meta,
    currentSchemaVersion,
    schemaVersionOk: currentSchemaVersion === meta.schema_version,
    triggersOk,
    eventsOk,
  };
}

function assertSideBindingMatches(
  inspection: SingleDbInspection,
  expectedSource: CdcSource,
  expectedWorkspaceKey: string,
): void {
  if (inspection.kind === "absent") {
    return;
  }
  if (inspection.kind === "corrupt") {
    if (
      (inspection.bindingWorkspaceKey !== null &&
        inspection.bindingWorkspaceKey !== expectedWorkspaceKey) ||
      (inspection.bindingSource !== null && inspection.bindingSource !== expectedSource)
    ) {
      throw new CdcCaptureError(
        "binding_conflict",
        "Existing CDC metadata belongs to a different workspace or source",
      );
    }
    throw new CdcCaptureError("corrupt_state", "Existing CDC capture metadata is corrupted");
  }
  if (
    inspection.meta.source !== expectedSource ||
    inspection.meta.workspace_key !== expectedWorkspaceKey
  ) {
    throw new CdcCaptureError(
      "binding_conflict",
      "Existing CDC metadata belongs to a different workspace or source",
    );
  }
}

function installSingleDb(
  db: DatabaseSync,
  source: CdcSource,
  selection: CdcSelection,
): void {
  withWriteTx(db, () => {
    const existingTriggers = db
      .prepare(
        "SELECT name, tbl_name FROM main.sqlite_master WHERE type = 'trigger' AND name GLOB '__nex_cdc_*'",
      )
      .all() as Array<Record<string, unknown>>;
    for (const row of existingTriggers) {
      if (typeof row.name !== "string" || typeof row.tbl_name !== "string" ||
          !["i", "u", "d"].some((op) => row.name === `${CDC_PREFIX}${op}_${row.tbl_name}`)) {
        throw new CdcCaptureError("trigger_mismatch", "Unrecognized capture trigger");
      }
      db.exec(`DROP TRIGGER main.${quoteIdent(row.name)}`);
    }

    db.exec(`DROP TABLE IF EXISTS main.${EVENTS_TABLE}`);
    db.exec(`DROP TABLE IF EXISTS main.${META_TABLE}`);
    db.exec(CREATE_META_SQL);
    db.exec(CREATE_EVENTS_SQL);

    const tables = discoverUserTables(db);
    const triggers = buildExpectedTriggers(tables);
    for (const trigger of triggers) {
      db.exec(trigger.sql);
    }

    const schemaVersion = readSchemaVersion(db);
    db.prepare(
      `INSERT INTO ${META_TABLE}(id, version, source, workspace_key, generation, schema_version, head, floor, max_events, state)
       VALUES (1, 1, ?, ?, ?, ?, 0, 0, ?, 'active')`,
    ).run(
      source,
      selection.workspaceKey,
      selection.generation,
      schemaVersion,
      selection.maxEvents,
    );
  });
}

function bestEffortPauseForGeneration(
  db: DatabaseSync,
  source: CdcSource,
  selection: CdcSelection,
): void {
  try {
    withWriteTx(db, () => {
      db.prepare(
        `UPDATE ${META_TABLE} SET state = 'paused' WHERE id = 1 AND source = ? AND workspace_key = ? AND generation = ?`,
      ).run(source, selection.workspaceKey, selection.generation);
    });
  } catch {
    // Best-effort invalidation of half-installed peer; never mask original error.
  }
}

function assertHealthyActiveSide(
  inspection: Extract<SingleDbInspection, { kind: "present" }>,
  expectedSource: CdcSource,
  selection: CdcSelection,
): void {
  if (
    inspection.meta.source !== expectedSource ||
    inspection.meta.workspace_key !== selection.workspaceKey ||
    inspection.meta.generation !== selection.generation ||
    inspection.meta.max_events !== selection.maxEvents
  ) {
    throw new CdcCaptureError(
      "binding_conflict",
      "CDC capture metadata does not match selection",
    );
  }
  if (inspection.meta.state !== "active") {
    throw new CdcCaptureError(
      "not_active",
      "CDC capture is not active; re-baseline with a new generation",
    );
  }
  if (!inspection.schemaVersionOk) {
    throw new CdcCaptureError(
      "schema_drift",
      "CDC capture schema version drifted; re-baseline required",
    );
  }
  if (!inspection.triggersOk) {
    throw new CdcCaptureError(
      "trigger_mismatch",
      "CDC capture triggers are missing or altered; re-baseline required",
    );
  }
  if (!inspection.eventsOk) {
    throw new CdcCaptureError(
      "sequence_gap",
      "CDC capture event log continuity check failed; re-baseline required",
    );
  }
}

/**
 * Enables persistent SQLite CDC capture across both `core` and `runtime`
 * databases for a validated workspace selection.
 *
 * - Idempotent when both databases are already active and healthy on the same
 *   `(workspaceKey, generation, maxEvents)` without resetting generation, head,
 *   floor, or schema_version.
 * - Rejects reusing a paused, overflowed, drifted, or half-installed generation;
 *   caller must supply a new generation for explicit rebuild.
 * - Rejects binding conflicts across workspaces or swapped database handles.
 * - If installing `runtime` fails after `core` succeeds, pauses `core` so the
 *   half-installed generation is immediately detectable and non-active.
 */
export function enableCapture(dbs: CdcDatabases, selection: CdcSelection): void {
  assertDistinctDatabases(dbs);
  validateSelection(selection);

  const coreState = withReadTx(dbs.core, () => inspectSingleDb(dbs.core));
  const runtimeState = withReadTx(dbs.runtime, () => inspectSingleDb(dbs.runtime));

  assertSideBindingMatches(coreState, "core", selection.workspaceKey);
  assertSideBindingMatches(runtimeState, "runtime", selection.workspaceKey);

  const corePresent = coreState.kind === "present" ? coreState : null;
  const runtimePresent = runtimeState.kind === "present" ? runtimeState : null;
  const coreSameGen =
    corePresent !== null && corePresent.meta.generation === selection.generation;
  const runtimeSameGen =
    runtimePresent !== null && runtimePresent.meta.generation === selection.generation;

  // Both sides already carry this generation: allow strictly idempotent no-op
  // only when both sides are still active, healthy, and matching config.
  if (coreSameGen && runtimeSameGen && corePresent !== null && runtimePresent !== null) {
    assertHealthyActiveSide(corePresent, "core", selection);
    assertHealthyActiveSide(runtimePresent, "runtime", selection);
    return;
  }

  // Half-installed on the same generation: never silently attach the missing
  // side to an already-started generation (events may have been missed).
  if (coreSameGen !== runtimeSameGen) {
    if (coreSameGen && corePresent !== null && corePresent.meta.state === "active") {
      bestEffortPauseForGeneration(dbs.core, "core", selection);
    }
    if (runtimeSameGen && runtimePresent !== null && runtimePresent.meta.state === "active") {
      bestEffortPauseForGeneration(dbs.runtime, "runtime", selection);
    }
    throw new CdcCaptureError(
      "half_installed",
      "CDC capture generation is half-installed; re-baseline with a new generation",
    );
  }

  // Fresh install or explicit controlled rebuild with a brand-new generation.
  installSingleDb(dbs.core, "core", selection);
  try {
    installSingleDb(dbs.runtime, "runtime", selection);
  } catch (err) {
    bestEffortPauseForGeneration(dbs.core, "core", selection);
    if (err instanceof CdcCaptureError) {
      throw err;
    }
    throw new CdcCaptureError(
      "half_installed",
      "CDC capture installation failed on runtime database; core capture paused",
    );
  }
}

/**
 * Pauses an installed CDC capture pair matching `selection`.
 * Preserves existing generation, watermarks, and triggers while stopping new
 * event writes. A paused generation cannot be silently resumed.
 */
export function pauseCapture(dbs: CdcDatabases, selection: CdcSelection): void {
  assertDistinctDatabases(dbs);
  validateSelection(selection);

  const coreState = withReadTx(dbs.core, () => inspectSingleDb(dbs.core));
  const runtimeState = withReadTx(dbs.runtime, () => inspectSingleDb(dbs.runtime));

  if (coreState.kind === "absent" && runtimeState.kind === "absent") {
    throw new CdcCaptureError("not_installed", "CDC capture is not installed");
  }
  if (coreState.kind === "absent" || runtimeState.kind === "absent") {
    // Still pause the present side if it matches this selection so it cannot
    // continue buffering unboundedly, then surface the half-installed state.
    if (
      coreState.kind === "present" &&
      coreState.meta.source === "core" &&
      coreState.meta.workspace_key === selection.workspaceKey &&
      coreState.meta.generation === selection.generation
    ) {
      bestEffortPauseForGeneration(dbs.core, "core", selection);
    }
    if (
      runtimeState.kind === "present" &&
      runtimeState.meta.source === "runtime" &&
      runtimeState.meta.workspace_key === selection.workspaceKey &&
      runtimeState.meta.generation === selection.generation
    ) {
      bestEffortPauseForGeneration(dbs.runtime, "runtime", selection);
    }
    throw new CdcCaptureError(
      "half_installed",
      "CDC capture is half-installed across core and runtime databases",
    );
  }

  assertSideBindingMatches(coreState, "core", selection.workspaceKey);
  assertSideBindingMatches(runtimeState, "runtime", selection.workspaceKey);

  if (coreState.kind !== "present" || runtimeState.kind !== "present") {
    throw new CdcCaptureError("corrupt_state", "CDC capture metadata is corrupted");
  }
  if (
    coreState.meta.generation !== selection.generation ||
    runtimeState.meta.generation !== selection.generation
  ) {
    throw new CdcCaptureError(
      "binding_conflict",
      "CDC capture generation does not match selection",
    );
  }

  const pauseSide = (db: DatabaseSync, source: CdcSource): void => {
    withWriteTx(db, () => {
      const result = db
        .prepare(
          `UPDATE ${META_TABLE} SET state = 'paused'
           WHERE id = 1 AND source = ? AND workspace_key = ? AND generation = ?`,
        )
        .run(source, selection.workspaceKey, selection.generation);
      if (toSafeInt(result.changes) !== 1) {
        throw new CdcCaptureError("corrupt_state", "Failed to pause CDC capture metadata");
      }
    });
  };

  pauseSide(dbs.core, "core");
  pauseSide(dbs.runtime, "runtime");
}

function pauseSingleIfInstalled(db: DatabaseSync): void {
  const exists = db
    .prepare(
      `SELECT 1 AS hit FROM main.sqlite_master WHERE type = 'table' AND name = '${META_TABLE}'`,
    )
    .get() as Record<string, unknown> | undefined;
  if (!exists) {
    return;
  }

  const row = db
    .prepare(`SELECT state FROM ${META_TABLE} WHERE id = 1`)
    .get() as Record<string, unknown> | undefined;
  if (!row || row.state === "paused") {
    return;
  }

  withWriteTx(db, () => {
    db.prepare(`UPDATE ${META_TABLE} SET state = 'paused' WHERE id = 1 AND state <> 'paused'`).run();
  });
}

/**
 * Stops source CDC capture when configuration is removed or on startup without
 * creating any CDC tables/triggers on unselected databases.
 *
 * - Strictly read-only no-op when `__nex_cdc_meta` does not exist.
 * - Preserves generation and watermarks when pausing so a paused generation
 *   cannot silently resume.
 */
export function pauseIfInstalled(dbs: CdcDatabases): void {
  assertDistinctDatabases(dbs);
  let firstError: unknown = null;
  for (const db of [dbs.core, dbs.runtime]) {
    try {
      pauseSingleIfInstalled(db);
    } catch (err) {
      if (firstError === null) {
        firstError = err;
      }
    }
  }
  if (firstError !== null) {
    if (firstError instanceof CdcCaptureError) {
      throw firstError;
    }
    throw new CdcCaptureError("corrupt_state", "Failed to pause installed CDC capture");
  }
}

/**
 * Reads and strictly validates the active CDC watermarks of both `core` and
 * `runtime` databases. Rejects any half-install, binding conflict, non-active
 * state, schema drift, trigger mismatch, or sequence gap.
 */
export function readCapture(
  dbs: CdcDatabases,
  selection: CdcSelection,
): { core: CdcWatermark; runtime: CdcWatermark } {
  assertDistinctDatabases(dbs);
  validateSelection(selection);

  const coreState = withReadTx(dbs.core, () => inspectSingleDb(dbs.core));
  const runtimeState = withReadTx(dbs.runtime, () => inspectSingleDb(dbs.runtime));

  if (coreState.kind === "absent" && runtimeState.kind === "absent") {
    throw new CdcCaptureError("not_installed", "CDC capture is not installed");
  }
  if (coreState.kind === "absent" || runtimeState.kind === "absent") {
    throw new CdcCaptureError(
      "half_installed",
      "CDC capture is half-installed across core and runtime databases",
    );
  }

  assertSideBindingMatches(coreState, "core", selection.workspaceKey);
  assertSideBindingMatches(runtimeState, "runtime", selection.workspaceKey);

  if (coreState.kind !== "present" || runtimeState.kind !== "present") {
    throw new CdcCaptureError("corrupt_state", "CDC capture metadata is corrupted");
  }

  assertHealthyActiveSide(coreState, "core", selection);
  assertHealthyActiveSide(runtimeState, "runtime", selection);

  return {
    core: {
      source: "core",
      workspace_key: coreState.meta.workspace_key,
      generation: coreState.meta.generation,
      schema_version: coreState.meta.schema_version,
      seq: coreState.meta.head,
    },
    runtime: {
      source: "runtime",
      workspace_key: runtimeState.meta.workspace_key,
      generation: runtimeState.meta.generation,
      schema_version: runtimeState.meta.schema_version,
      seq: runtimeState.meta.head,
    },
  };
}

export interface CdcAckSideProgress {
  floor: number;
  head: number;
  targetSeq: number;
  deleted: number;
  done: boolean;
}

export interface CdcAckProgress {
  core: CdcAckSideProgress;
  runtime: CdcAckSideProgress;
  done: boolean;
}

export interface CdcAckOptions {
  maxEventsPerDb?: number;
}

const DEFAULT_ACK_MAX_EVENTS_PER_DB = 500;

function assertAckSideValid(
  state: SingleDbInspection,
  watermark: CdcWatermark,
): Extract<SingleDbInspection, { kind: "present" }> {
  if (state.kind === "absent") {
    throw new CdcCaptureError("not_installed", "CDC capture is not installed");
  }
  if (state.kind === "corrupt") {
    throw new CdcCaptureError("corrupt_state", "CDC capture metadata is corrupted");
  }
  if (
    state.meta.source !== watermark.source ||
    state.meta.workspace_key !== watermark.workspace_key ||
    state.meta.generation !== watermark.generation
  ) {
    throw new CdcCaptureError(
      "binding_conflict",
      "CDC capture watermark does not match installed binding",
    );
  }
  if (state.meta.state !== "active") {
    throw new CdcCaptureError(
      "not_active",
      "CDC capture is not active; acknowledgement rejected",
    );
  }
  if (!state.schemaVersionOk || state.meta.schema_version !== watermark.schema_version) {
    throw new CdcCaptureError(
      "schema_drift",
      "CDC capture schema version mismatch; acknowledgement rejected",
    );
  }
  if (!state.triggersOk) {
    throw new CdcCaptureError(
      "trigger_mismatch",
      "CDC capture triggers are missing or altered; acknowledgement rejected",
    );
  }
  if (!state.eventsOk) {
    throw new CdcCaptureError(
      "sequence_gap",
      "CDC capture event log continuity check failed; acknowledgement rejected",
    );
  }
  if (watermark.seq < state.meta.floor || watermark.seq > state.meta.head) {
    throw new CdcCaptureError(
      "cursor_out_of_range",
      "CDC capture watermark sequence is out of valid range",
    );
  }
  return state;
}

function advanceSingleDbBounded(
  db: DatabaseSync,
  watermark: CdcWatermark,
  maxDelete: number,
): CdcAckSideProgress {
  return withWriteTx(db, () => {
    const state = assertAckSideValid(inspectSingleDb(db), watermark);
    const currentFloor = state.meta.floor;
    const currentHead = state.meta.head;
    if (watermark.seq === currentFloor) {
      return {
        floor: currentFloor,
        head: currentHead,
        targetSeq: watermark.seq,
        deleted: 0,
        done: true,
      };
    }

    const nextFloor = Math.min(watermark.seq, currentFloor + maxDelete);
    const expectedDelete = nextFloor - currentFloor;
    const deleted = db.prepare(`DELETE FROM ${EVENTS_TABLE} WHERE seq <= ?`).run(nextFloor);
    if (toSafeInt(deleted.changes) !== expectedDelete) {
      throw new CdcCaptureError("sequence_gap", "CDC capture event deletion count mismatch");
    }

    const updated = db
      .prepare(
        `UPDATE ${META_TABLE}
         SET floor = ?
         WHERE id = 1
           AND source = ?
           AND workspace_key = ?
           AND generation = ?
           AND state = 'active'
           AND schema_version = ?
           AND floor = ?
           AND head >= ?`,
      )
      .run(
        nextFloor,
        watermark.source,
        watermark.workspace_key,
        watermark.generation,
        watermark.schema_version,
        currentFloor,
        nextFloor,
      );
    if (toSafeInt(updated.changes) !== 1) {
      throw new CdcCaptureError("corrupt_state", "Failed to advance CDC capture floor");
    }

    return {
      floor: nextFloor,
      head: currentHead,
      targetSeq: watermark.seq,
      deleted: expectedDelete,
      done: nextFloor === watermark.seq,
    };
  });
}

/**
 * Advances `floor` and prunes acknowledged events up to `watermark.seq` on a
 * single capture database after durable target confirmation.
 *
 * Strictly rejects any binding/generation/schema mismatch, non-active state,
 * trigger tampering, sequence gap, or out-of-range cursor (`seq < floor` or
 * `seq > head`).
 */
export function acknowledgeCapture(db: DatabaseSync, watermark: CdcWatermark): void {
  if (!db) {
    throw new CdcCaptureError("invalid_watermark", "Database handle is required");
  }
  validateWatermark(watermark);

  withWriteTx(db, () => {
    const state = assertAckSideValid(inspectSingleDb(db), watermark);
    if (watermark.seq === state.meta.floor) {
      return;
    }

    db.prepare(`DELETE FROM ${EVENTS_TABLE} WHERE seq <= ?`).run(watermark.seq);
    const updated = db
      .prepare(
        `UPDATE ${META_TABLE}
         SET floor = ?
         WHERE id = 1
           AND source = ?
           AND workspace_key = ?
           AND generation = ?
           AND state = 'active'
           AND schema_version = ?
           AND floor <= ?
           AND head >= ?`,
      )
      .run(
        watermark.seq,
        watermark.source,
        watermark.workspace_key,
        watermark.generation,
        watermark.schema_version,
        watermark.seq,
        watermark.seq,
      );
    if (toSafeInt(updated.changes) !== 1) {
      throw new CdcCaptureError("corrupt_state", "Failed to advance CDC capture floor");
    }
  });
}

/**
 * Pre-validates both `core` and `runtime` capture databases against confirmed
 * watermarks before advancing `floor` in bounded batches on each database.
 *
 * - Rejects before modifying either database if either side fails binding,
 *   active state, schema version, trigger, continuity, or `floor <= seq <= head`
 *   checks.
 * - Limits rows pruned per call (`maxEventsPerDb`) so main-thread latency stays
 *   bounded and crash recovery with the same receipt is safely idempotent.
 */
export function acknowledgeCapturePair(
  dbs: CdcDatabases,
  watermarks: { core: CdcWatermark; runtime: CdcWatermark },
  options?: CdcAckOptions,
): CdcAckProgress {
  assertDistinctDatabases(dbs);
  if (!watermarks || typeof watermarks !== "object") {
    throw new CdcCaptureError("invalid_watermark", "Core and runtime watermarks are required");
  }
  validateWatermark(watermarks.core);
  validateWatermark(watermarks.runtime);
  if (
    watermarks.core.source !== "core" ||
    watermarks.runtime.source !== "runtime" ||
    watermarks.core.workspace_key !== watermarks.runtime.workspace_key ||
    watermarks.core.generation !== watermarks.runtime.generation
  ) {
    throw new CdcCaptureError(
      "binding_conflict",
      "Core and runtime watermarks must belong to the same workspace and generation",
    );
  }

  const maxDelete = options?.maxEventsPerDb ?? DEFAULT_ACK_MAX_EVENTS_PER_DB;
  if (!Number.isSafeInteger(maxDelete) || maxDelete < MAX_EVENTS_MIN || maxDelete > MAX_EVENTS_MAX) {
    throw new CdcCaptureError("invalid_selection", "Invalid CDC ack batch size");
  }

  const coreState = withReadTx(dbs.core, () => inspectSingleDb(dbs.core));
  const runtimeState = withReadTx(dbs.runtime, () => inspectSingleDb(dbs.runtime));

  if (coreState.kind === "absent" && runtimeState.kind === "absent") {
    throw new CdcCaptureError("not_installed", "CDC capture is not installed");
  }
  if (coreState.kind === "absent" || runtimeState.kind === "absent") {
    throw new CdcCaptureError(
      "half_installed",
      "CDC capture is half-installed across core and runtime databases",
    );
  }

  const validCore = assertAckSideValid(coreState, watermarks.core);
  const validRuntime = assertAckSideValid(runtimeState, watermarks.runtime);

  if (
    watermarks.core.seq === validCore.meta.floor &&
    watermarks.runtime.seq === validRuntime.meta.floor
  ) {
    return {
      core: {
        floor: validCore.meta.floor,
        head: validCore.meta.head,
        targetSeq: watermarks.core.seq,
        deleted: 0,
        done: true,
      },
      runtime: {
        floor: validRuntime.meta.floor,
        head: validRuntime.meta.head,
        targetSeq: watermarks.runtime.seq,
        deleted: 0,
        done: true,
      },
      done: true,
    };
  }

  const coreProgress = advanceSingleDbBounded(dbs.core, watermarks.core, maxDelete);
  const runtimeProgress = advanceSingleDbBounded(dbs.runtime, watermarks.runtime, maxDelete);
  return {
    core: coreProgress,
    runtime: runtimeProgress,
    done: coreProgress.done && runtimeProgress.done,
  };
}
