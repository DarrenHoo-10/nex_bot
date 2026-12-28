import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import {
  CdcCaptureError,
  acknowledgeCapture,
  enableCapture,
  pauseCapture,
  pauseIfInstalled,
  readCapture,
} from "./capture.ts";
import type { CdcDatabases, CdcSelection } from "./types.ts";

const WORKSPACE_A = "a".repeat(64);
const WORKSPACE_B = "b".repeat(64);
const GEN_1 = "1".repeat(32);
const GEN_2 = "2".repeat(32);
const GEN_3 = "3".repeat(32);

const dirs: string[] = [];
const openedDbs: DatabaseSync[] = [];

afterEach(() => {
  for (const db of openedDbs.splice(0)) {
    try {
      db.close();
    } catch {
      // Ignore already closed handles.
    }
  }
  for (const dir of dirs.splice(0)) {
    if (
      path.dirname(dir) !== os.tmpdir() ||
      !path.basename(dir).startsWith("nex-cdc-capture-")
    ) {
      throw new Error("Unsafe temp cleanup path");
    }
    rmSync(dir, { recursive: true, force: true });
  }
});

function createPair(options?: { seedSchema?: boolean }): {
  dir: string;
  corePath: string;
  runtimePath: string;
  dbs: CdcDatabases;
} {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-cdc-capture-"));
  dirs.push(dir);
  const corePath = path.join(dir, "core.db");
  const runtimePath = path.join(dir, "runtime.db");
  const core = new DatabaseSync(corePath);
  const runtime = new DatabaseSync(runtimePath);
  openedDbs.push(core, runtime);

  if (options?.seedSchema !== false) {
    core.exec(`
      PRAGMA foreign_keys = ON;
      CREATE TABLE items (
        id TEXT PRIMARY KEY,
        secret_token TEXT NOT NULL,
        body TEXT NOT NULL
      ) STRICT;
      CREATE TABLE shared_name (
        id INTEGER PRIMARY KEY,
        label TEXT NOT NULL
      );
      CREATE TABLE parents (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL
      );
      CREATE TABLE children (
        id INTEGER PRIMARY KEY,
        parent_id INTEGER NOT NULL REFERENCES parents(id) ON DELETE CASCADE,
        note TEXT NOT NULL
      );
      CREATE TABLE retired_keys (
        digest TEXT PRIMARY KEY
      ) WITHOUT ROWID;
      CREATE TABLE shadowed_rowid (
        rowid TEXT PRIMARY KEY,
        val TEXT NOT NULL
      );
      CREATE TABLE "Quoted-Table 1" (
        id INTEGER PRIMARY KEY,
        payload TEXT NOT NULL
      );
      CREATE VIRTUAL TABLE notes_fts USING fts5(doc_id UNINDEXED, content);
    `);

    runtime.exec(`
      CREATE TABLE shared_name (
        id INTEGER PRIMARY KEY,
        state TEXT NOT NULL
      );
      CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        title TEXT NOT NULL
      ) STRICT;
    `);
  }

  return { dir, corePath, runtimePath, dbs: { core, runtime } };
}

function reopen(corePath: string, runtimePath: string): CdcDatabases {
  const core = new DatabaseSync(corePath);
  const runtime = new DatabaseSync(runtimePath);
  openedDbs.push(core, runtime);
  return { core, runtime };
}

function readEvents(db: DatabaseSync): Array<Record<string, unknown>> {
  return db
    .prepare(
      "SELECT seq, table_name, op, old_rowid, new_rowid, at_ms FROM __nex_cdc_events ORDER BY seq",
    )
    .all() as Array<Record<string, unknown>>;
}

function readMeta(db: DatabaseSync): Record<string, unknown> | undefined {
  return db.prepare("SELECT * FROM __nex_cdc_meta WHERE id = 1").get() as
    | Record<string, unknown>
    | undefined;
}

describe("Node SQLite CDC capture", () => {
  it("captures I/U/D, REPLACE, UPSERT, cascades, rollbacks, WITHOUT ROWID, shadowed rowid, and special/same-named tables without leaking secrets or changing pragmas", () => {
    const { corePath, runtimePath, dbs } = createPair();
    const selection: CdcSelection = {
      workspaceKey: WORKSPACE_A,
      generation: GEN_1,
      maxEvents: 50,
    };

    dbs.core.exec(`
      CREATE TABLE notes_fts_parent(id INTEGER PRIMARY KEY);
      CREATE TRIGGER abnexXcdcYkeep AFTER INSERT ON items BEGIN SELECT 1; END;
    `);
    const recursiveBefore = dbs.core.prepare("PRAGMA recursive_triggers").get();
    enableCapture(dbs, selection);
    expect(dbs.core.prepare("PRAGMA recursive_triggers").get()).toEqual(recursiveBefore);

    // Virtual table and FTS5 shadow tables must not have CDC triggers.
    const triggers = (
      dbs.core
        .prepare("SELECT name, tbl_name FROM sqlite_master WHERE type='trigger' AND name GLOB '__nex_cdc_*'")
        .all() as Array<{ name: string; tbl_name: string }>
    ).map((r) => r.tbl_name);
    expect(triggers).not.toContain("notes_fts");
    expect(triggers).toContain("notes_fts_parent");
    expect(triggers).not.toContain("notes_fts_data");
    expect(dbs.core.prepare("SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='abnexXcdcYkeep'").get()).toBeDefined();
    expect(triggers).toContain("items");
    expect(triggers).toContain("retired_keys");
    expect(triggers).toContain("shadowed_rowid");
    expect(triggers).toContain("Quoted-Table 1");

    // Plain I/U/D + secret payload must never appear in __nex_cdc_events.
    const secretVal = "sk-fixture-secret-must-not-appear-in-cdc-log";
    dbs.core
      .prepare("INSERT INTO items(id, secret_token, body) VALUES (?, ?, ?)")
      .run("k1", secretVal, "hello");
    dbs.core.prepare("UPDATE items SET body = ? WHERE id = ?").run("updated", "k1");
    dbs.core.prepare("DELETE FROM items WHERE id = ?").run("k1");

    // INSERT OR REPLACE + UPSERT (ON CONFLICT DO UPDATE).
    dbs.core
      .prepare("INSERT OR REPLACE INTO items(id, secret_token, body) VALUES (?, ?, ?)")
      .run("k2", secretVal, "v1");
    dbs.core
      .prepare("INSERT OR REPLACE INTO items(id, secret_token, body) VALUES (?, ?, ?)")
      .run("k2", secretVal, "v2");
    dbs.core
      .prepare(
        "INSERT INTO items(id, secret_token, body) VALUES (?, ?, ?) ON CONFLICT(id) DO UPDATE SET body = excluded.body",
      )
      .run("k2", secretVal, "v3");

    // Foreign key ON DELETE CASCADE + transaction ROLLBACK reverts both business & CDC rows.
    dbs.core.prepare("INSERT INTO parents(id, name) VALUES (10, 'p1')").run();
    dbs.core.prepare("INSERT INTO children(id, parent_id, note) VALUES (100, 10, 'c1')").run();
    dbs.core.exec("BEGIN");
    dbs.core.prepare("DELETE FROM parents WHERE id = 10").run();
    dbs.core.exec("ROLLBACK");
    expect(
      (dbs.core.prepare("SELECT count(*) AS n FROM children").get() as { n: number }).n,
    ).toBe(1);
    dbs.core.prepare("DELETE FROM parents WHERE id = 10").run();
    expect(
      (dbs.core.prepare("SELECT count(*) AS n FROM children").get() as { n: number }).n,
    ).toBe(0);

    // WITHOUT ROWID, shadowed rowid (TEXT), and quoted table name must succeed under STRICT events table.
    dbs.core.prepare("INSERT INTO retired_keys(digest) VALUES ('d1')").run();
    dbs.core.prepare("INSERT INTO shadowed_rowid(rowid, val) VALUES ('not-an-int', 'x')").run();
    dbs.core.prepare('INSERT INTO "Quoted-Table 1"(id, payload) VALUES (1, ?)').run("ok");

    // Same table name in core and runtime tracks independent sequences.
    dbs.core.prepare("INSERT INTO shared_name(id, label) VALUES (1, 'core-side')").run();
    dbs.runtime.prepare("INSERT INTO shared_name(id, state) VALUES (1, 'runtime-side')").run();

    const coreEvents = readEvents(dbs.core);
    const runtimeEvents = readEvents(dbs.runtime);

    // Verify contiguous sequences from 1..head and zero secret leakage.
    expect(coreEvents.map((e) => e.seq)).toEqual(coreEvents.map((_, idx) => idx + 1));
    expect(runtimeEvents.map((e) => e.seq)).toEqual([1]);
    expect(JSON.stringify(coreEvents)).not.toContain(secretVal);
    expect(JSON.stringify(coreEvents)).not.toContain("k1");

    expect(coreEvents.filter((e) => e.table_name === "children").map((e) => e.op)).toEqual(["I", "D"]);
    expect(coreEvents.filter((e) => e.table_name === "parents").map((e) => e.op)).toEqual(["I", "D"]);

    const withoutRowidEvt = coreEvents.find((e) => e.table_name === "retired_keys");
    expect(withoutRowidEvt?.old_rowid).toBeNull();
    expect(withoutRowidEvt?.new_rowid).toBeNull();

    const shadowedEvt = coreEvents.find((e) => e.table_name === "shadowed_rowid");
    expect(shadowedEvt?.old_rowid).toBeNull();
    expect(shadowedEvt?.new_rowid).toBeNull();

    const upsertEvts = coreEvents.filter((e) => e.table_name === "items");
    expect(upsertEvts.map((e) => e.op)).toEqual(["I", "U", "D", "I", "I", "U"]);

    // Persistence across restart + idempotent enableCapture does not reset generation or watermarks.
    const beforeRestart = readCapture(dbs, selection);
    dbs.core.close();
    dbs.runtime.close();

    const reopened = reopen(corePath, runtimePath);
    enableCapture(reopened, selection);
    const afterRestart = readCapture(reopened, selection);
    expect(afterRestart).toEqual(beforeRestart);
    expect(afterRestart.core.seq).toBe(coreEvents.length);
    expect(afterRestart.runtime.seq).toBe(1);

    // Bounded acknowledgement prunes up to watermark.seq and frees capacity.
    acknowledgeCapture(reopened.core, afterRestart.core);
    expect(readMeta(reopened.core)?.floor).toBe(afterRestart.core.seq);
    expect(readEvents(reopened.core)).toEqual([]);

    // Out-of-range ack (below floor or above head) is rejected.
    expect(() =>
      acknowledgeCapture(reopened.core, {
        ...afterRestart.core,
        seq: afterRestart.core.seq - 1,
      }),
    ).toThrow(CdcCaptureError);
    expect(() =>
      acknowledgeCapture(reopened.core, {
        ...afterRestart.core,
        seq: afterRestart.core.seq + 1,
      }),
    ).toThrow(CdcCaptureError);
  });

  it("caps log at max_events by transitioning to overflow without breaking business writes, and refuses read/ack/same-gen resume", () => {
    const { dbs } = createPair();
    const selection: CdcSelection = {
      workspaceKey: WORKSPACE_A,
      generation: GEN_1,
      maxEvents: 2,
    };
    enableCapture(dbs, selection);

    dbs.runtime.prepare("INSERT INTO sessions(id, title) VALUES ('s1', 'one')").run();
    dbs.runtime.prepare("INSERT INTO sessions(id, title) VALUES ('s2', 'two')").run();
    expect(readMeta(dbs.runtime)?.state).toBe("active");
    expect(readCapture(dbs, selection).runtime.seq).toBe(2);

    // Third write triggers overflow in the same transaction, stops capturing, and succeeds.
    dbs.runtime.prepare("INSERT INTO sessions(id, title) VALUES ('s3', 'three')").run();
    dbs.runtime.prepare("INSERT INTO sessions(id, title) VALUES ('s4', 'four')").run();
    expect(
      (dbs.runtime.prepare("SELECT count(*) AS n FROM sessions").get() as { n: number }).n,
    ).toBe(4);
    expect(readMeta(dbs.runtime)?.state).toBe("overflow");
    expect(readMeta(dbs.runtime)?.head).toBe(2);
    expect(readEvents(dbs.runtime)).toHaveLength(2);

    // Read, ack, and same-generation re-enable must all fail closed.
    expect(() => readCapture(dbs, selection)).toThrow(CdcCaptureError);
    expect(() => enableCapture(dbs, selection)).toThrow(CdcCaptureError);
    expect(() =>
      acknowledgeCapture(dbs.runtime, {
        source: "runtime",
        workspace_key: WORKSPACE_A,
        generation: GEN_1,
        schema_version: Number(readMeta(dbs.runtime)?.schema_version),
        seq: 2,
      }),
    ).toThrow(CdcCaptureError);

    // Explicit rebuild with a NEW generation restores active capture cleanly at seq 0.
    const nextSelection: CdcSelection = {
      workspaceKey: WORKSPACE_A,
      generation: GEN_2,
      maxEvents: 10,
    };
    enableCapture(dbs, nextSelection);
    const wm = readCapture(dbs, nextSelection);
    expect(wm.core.generation).toBe(GEN_2);
    expect(wm.runtime.generation).toBe(GEN_2);
    expect(wm.runtime.seq).toBe(0);
  });

  it("handles pauseIfInstalled read-only when absent, pauses without allowing silent same-gen resume, and supports empty DBs", () => {
    const { corePath, runtimePath, dbs } = createPair({ seedSchema: false });

    // Unselected/uninstalled DBs must stay untouched (strictly read-only).
    pauseIfInstalled(dbs);
    expect(
      dbs.core
        .prepare("SELECT count(*) AS n FROM sqlite_master WHERE name GLOB '__nex_cdc_*'")
        .get(),
    ).toEqual({ n: 0 });
    expect(
      dbs.runtime
        .prepare("SELECT count(*) AS n FROM sqlite_master WHERE name GLOB '__nex_cdc_*'")
        .get(),
    ).toEqual({ n: 0 });

    // Empty databases (0 user tables) can enable and read cleanly.
    const sel: CdcSelection = {
      workspaceKey: WORKSPACE_A,
      generation: GEN_1,
      maxEvents: 10,
    };
    enableCapture(dbs, sel);
    expect(readCapture(dbs, sel).core.seq).toBe(0);

    // pauseIfInstalled stops capture persistently; same generation cannot resume or read.
    pauseIfInstalled(dbs);
    expect(readMeta(dbs.core)?.state).toBe("paused");
    expect(readMeta(dbs.runtime)?.state).toBe("paused");
    expect(() => readCapture(dbs, sel)).toThrow(CdcCaptureError);
    expect(() => enableCapture(dbs, sel)).toThrow(CdcCaptureError);

    // Reopen to verify paused state persists and still refuses silent resume.
    dbs.core.close();
    dbs.runtime.close();
    const reopened = reopen(corePath, runtimePath);
    expect(() => enableCapture(reopened, sel)).toThrow(CdcCaptureError);

    // pauseCapture is also idempotent on matching paused generation.
    pauseCapture(reopened, sel);
    expect(readMeta(reopened.core)?.state).toBe("paused");

    // Rebuilding with a new generation succeeds.
    const sel2: CdcSelection = { ...sel, generation: GEN_2 };
    enableCapture(reopened, sel2);
    expect(readCapture(reopened, sel2).runtime.generation).toBe(GEN_2);
  });

  it("detects half-installation, binding conflicts, dropped triggers, column changes, and sequence gaps", () => {
    const { dbs } = createPair();
    const sel1: CdcSelection = {
      workspaceKey: WORKSPACE_A,
      generation: GEN_1,
      maxEvents: 20,
    };
    enableCapture(dbs, sel1);

    // Rejects wrong workspace binding and swapped handles.
    expect(() =>
      enableCapture(dbs, { workspaceKey: WORKSPACE_B, generation: GEN_2, maxEvents: 20 }),
    ).toThrow(CdcCaptureError);
    expect(() =>
      readCapture({ core: dbs.runtime, runtime: dbs.core }, sel1),
    ).toThrow(CdcCaptureError);
    expect(() => enableCapture({ core: dbs.core, runtime: dbs.core }, sel1)).toThrow(
      CdcCaptureError,
    );

    // Trigger deletion causes immediate readCapture rejection.
    dbs.core.exec("DROP TRIGGER __nex_cdc_i_items");
    expect(() => readCapture(dbs, sel1)).toThrow(CdcCaptureError);

    // Rebuild cleanly with GEN_2, then test column alteration (schema drift).
    const sel2: CdcSelection = { ...sel1, generation: GEN_2 };
    enableCapture(dbs, sel2);
    dbs.core.exec("ALTER TABLE items ADD COLUMN extra TEXT");
    expect(() => readCapture(dbs, sel2)).toThrow(CdcCaptureError);

    // Rebuild cleanly with GEN_3, then simulate half-installation (drop runtime CDC tables).
    const sel3: CdcSelection = { ...sel1, generation: GEN_3 };
    enableCapture(dbs, sel3);
    dbs.runtime.exec("DROP TABLE __nex_cdc_events; DROP TABLE __nex_cdc_meta;");
    for (const row of dbs.runtime
      .prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND name GLOB '__nex_cdc_*'")
      .all() as Array<{ name: string }>) {
      dbs.runtime.exec(`DROP TRIGGER "${row.name}"`);
    }
    expect(() => readCapture(dbs, sel3)).toThrow(CdcCaptureError);
    // Re-enabling the same half-installed generation must fail and pause core.
    expect(() => enableCapture(dbs, sel3)).toThrow(CdcCaptureError);
    expect(readMeta(dbs.core)?.state).toBe("paused");

    // Sequence gap inside (floor, head] is rejected by both readCapture and acknowledgeCapture.
    const sel4: CdcSelection = {
      workspaceKey: WORKSPACE_A,
      generation: "4".repeat(32),
      maxEvents: 20,
    };
    enableCapture(dbs, sel4);
    dbs.runtime.prepare("INSERT INTO sessions(id, title) VALUES ('g1', 'a')").run();
    dbs.runtime.prepare("INSERT INTO sessions(id, title) VALUES ('g2', 'b')").run();
    const wm4 = readCapture(dbs, sel4);
    dbs.runtime.exec("DELETE FROM __nex_cdc_events WHERE seq = 1");
    expect(() => readCapture(dbs, sel4)).toThrow(CdcCaptureError);
    expect(() => acknowledgeCapture(dbs.runtime, wm4.runtime)).toThrow(CdcCaptureError);
  });

  it("pauses core automatically when non-atomic installation fails on runtime", () => {
    const { corePath, runtimePath, dbs } = createPair();
    dbs.runtime.close();
    const readOnlyRuntime = new DatabaseSync(runtimePath, { readOnly: true });
    openedDbs.push(readOnlyRuntime);

    const sel: CdcSelection = {
      workspaceKey: WORKSPACE_A,
      generation: GEN_1,
      maxEvents: 20,
    };
    expect(() =>
      enableCapture({ core: dbs.core, runtime: readOnlyRuntime }, sel),
    ).toThrow(CdcCaptureError);

    // Core was invalidated to paused so the half-installed generation cannot silently run.
    expect(readMeta(dbs.core)?.state).toBe("paused");
    expect(() =>
      readCapture({ core: dbs.core, runtime: readOnlyRuntime }, sel),
    ).toThrow(CdcCaptureError);

    // Original business writes continue unaffected on core.
    dbs.core
      .prepare("INSERT INTO items(id, secret_token, body) VALUES ('ok', 'tok', 'works')")
      .run();
    expect(readEvents(dbs.core)).toEqual([]);

    // Reopening both writable and rebuilding with a new generation succeeds cleanly.
    readOnlyRuntime.close();
    dbs.core.close();
    const writable = reopen(corePath, runtimePath);
    const sel2: CdcSelection = { ...sel, generation: GEN_2 };
    enableCapture(writable, sel2);
    expect(readCapture(writable, sel2).core.generation).toBe(GEN_2);
  });
});
