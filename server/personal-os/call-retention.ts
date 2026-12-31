import { createHash } from "node:crypto";
import type { DatabaseSync } from "node:sqlite";

const day = 86_400_000;
const detailsAge = 7 * day;
const summaryAge = 30 * day;
export const retentionKey = (...parts: (string | number | null)[]) =>
  createHash("sha256").update(JSON.stringify(parts)).digest("hex");

// Keep protocol proofs independently of human-readable history. A stale Pi
// projection or an offline executor may return after the summary is gone.
const keysSchema = "CREATE TABLE IF NOT EXISTS retired_call_keys (digest TEXT PRIMARY KEY) WITHOUT ROWID;";

export const nodeRetentionSchema = keysSchema + `
  CREATE TABLE IF NOT EXISTS node_call_summaries(binding_id TEXT NOT NULL,call_id TEXT NOT NULL,
    capability TEXT NOT NULL,operation TEXT,status TEXT NOT NULL,received_at INTEGER NOT NULL,finished_at INTEGER NOT NULL,
    acknowledged_at INTEGER NOT NULL,PRIMARY KEY(binding_id,call_id)) WITHOUT ROWID;
  CREATE INDEX IF NOT EXISTS node_ack_age ON node_calls(result_acknowledged_at) WHERE result_acknowledged_at IS NOT NULL;
`;

export function pruneNodeCalls(db: DatabaseSync, at = Date.now()) {
  db.exec("BEGIN IMMEDIATE");
  try {
    const rows = db.prepare(`SELECT binding_id,call_id,capability,status,received_at,finished_at,result_acknowledged_at,
      CASE WHEN capability='device.computer' THEN json_extract(arguments_json,'$.operation') END AS operation
      FROM node_calls WHERE result_acknowledged_at<=? AND finished_at IS NOT NULL ORDER BY result_acknowledged_at LIMIT 64`).all(at-detailsAge);
    for (const r of rows) {
      db.prepare("INSERT OR IGNORE INTO retired_call_keys VALUES(?)").run(retentionKey("node",String(r.binding_id),String(r.call_id)));
      db.prepare("INSERT INTO node_call_summaries VALUES(?,?,?,?,?,?,?,?)")
        .run(r.binding_id, r.call_id, r.capability, r.operation, r.status, r.received_at, r.finished_at, r.result_acknowledged_at);
      db.prepare("DELETE FROM node_calls WHERE binding_id=? AND call_id=?").run(r.binding_id,r.call_id);
    }
    db.prepare("DELETE FROM node_call_summaries WHERE acknowledged_at<=?").run(at-summaryAge);
    db.exec("COMMIT");
  } catch (error) { db.exec("ROLLBACK"); throw error; }
}
