import { createHash } from "node:crypto";
const day = 86_400_000;
const detailsAge = 7 * day;
const summaryAge = 30 * day;
const expired = JSON.stringify({ error: "调用详情已过期" });
export const retentionKey = (...parts) => createHash("sha256").update(JSON.stringify(parts)).digest("hex");
// Keep protocol proofs independently of human-readable history. A stale Pi
// projection or an offline executor may return after the summary is gone.
const keysSchema = "CREATE TABLE IF NOT EXISTS retired_call_keys (digest TEXT PRIMARY KEY) WITHOUT ROWID;";
export const callRetentionSchema = `
  ALTER TABLE tool_calls ADD COLUMN retention_stage INTEGER NOT NULL DEFAULT 0;
  ALTER TABLE device_calls ADD COLUMN result_in_tool INTEGER NOT NULL DEFAULT 0;
  ALTER TABLE device_calls ADD COLUMN wire_hash TEXT;
  CREATE VIEW device_call_receipts AS SELECT d.id,d.status,d.result_hash,
    CASE WHEN d.result_in_tool=1 THEN t.result_json ELSE d.result_json END AS result_json
    FROM device_calls d JOIN tool_calls t ON t.id=d.id;
  CREATE INDEX call_retention_age ON tool_calls(retention_stage,created_at);
  ${keysSchema}
  UPDATE device_calls AS d SET result_in_tool=1,result_json='null'
    WHERE result_json IS NOT NULL AND EXISTS (SELECT 1 FROM tool_calls t
      WHERE t.id=d.id AND t.result_hash=d.result_hash AND t.result_json=d.result_json);
`;
export function pruneCoreCalls(store, at = Date.now()) {
    return store.transaction(() => {
        const calls = store.all(`SELECT c.id,c.task_id,c.runtime_session_id,c.assistant_entry_id,c.provider_tool_call_id,
      c.tool_name,c.status,c.retention_stage,c.argument_hash,d.device_id,d.grant_id,
      coalesce(d.wire_hash,d.result_hash) receipt_hash,max(k.ended_at,coalesce(d.received_at,0)) settled_at
      FROM tool_calls c JOIN tasks k ON k.id=c.task_id LEFT JOIN device_calls d ON d.id=c.id
      WHERE c.retention_stage<2 AND c.created_at<=? AND k.ended_at IS NOT NULL
        AND c.status IN ('succeeded','failed','rejected','cancelled')
        AND (d.id IS NULL OR d.status IN ('succeeded','failed','cancelled'))
        AND max(k.ended_at,coalesce(d.received_at,0))<=CASE c.retention_stage WHEN 0 THEN ? ELSE ? END
        AND NOT EXISTS (SELECT 1 FROM agent_job_reports r JOIN agent_jobs j ON j.id=r.job_id
          WHERE r.task_id=k.id AND r.waiting_for IS NOT NULL AND r.state='blocked' AND j.stopped_at IS NULL
            AND r.id=(SELECT id FROM agent_job_reports WHERE job_id=j.id ORDER BY created_at DESC,rowid DESC LIMIT 1))
      ORDER BY c.created_at LIMIT 64`, at - detailsAge, at - detailsAge, at - summaryAge);
        if (!calls.length)
            return undefined;
        store.run("UPDATE memory_privacy_maintenance SET active=1 WHERE id=1");
        for (const c of calls) {
            if (c.retention_stage === 0) {
                store.run(`UPDATE tool_calls SET arguments_json=CASE WHEN tool_name IN ('device.computer','device.phone')
          THEN json_object('operation',json_extract(arguments_json,'$.operation')) ELSE '{}' END,
          canonical_envelope='{}',authorization_snapshot_json=NULL,result_json=?,result_artifact_id=NULL,
          target_id=CASE WHEN tool_name='web.fetch' THEN 'web.fetch' ELSE target_id END,
          retention_stage=1 WHERE id=?`, expired, c.id);
                store.run("UPDATE device_calls SET result_json='null',result_in_tool=1 WHERE id=? AND result_json IS NOT NULL", c.id);
                store.run("UPDATE call_reconciliations SET evidence_json='{}' WHERE tool_call_id=?", c.id);
            }
            if (Number(c.settled_at) > at - summaryAge)
                continue;
            const remember = (...parts) => store.run("INSERT OR IGNORE INTO retired_call_keys VALUES(?)", retentionKey(...parts));
            remember("proposal", c.runtime_session_id, c.assistant_entry_id, c.provider_tool_call_id);
            if (c.device_id && c.receipt_hash)
                remember("receipt", c.device_id, c.id, c.argument_hash, c.receipt_hash);
            // Keep the original retry fence after the underlying effect history expires.
            if (c.status === "succeeded" && !retrySafeTools.includes(String(c.tool_name)))
                remember("effect", c.task_id);
            store.run("DELETE FROM device_calls WHERE id=?", c.id);
            if (c.grant_id)
                store.run(`DELETE FROM device_grants WHERE id=?
        AND NOT EXISTS (SELECT 1 FROM approvals WHERE device_grant_id=?)
        AND NOT EXISTS (SELECT 1 FROM device_calls WHERE grant_id=?)`, c.grant_id, c.grant_id, c.grant_id);
            try {
                store.run("DELETE FROM tool_calls WHERE id=?", c.id);
            }
            catch (error) {
                // Some business records (e.g. approvals and delegated jobs) have
                // immutable foreign keys to the call. Leave only their required anchor.
                if (!(error instanceof Error) || !error.message.includes("FOREIGN KEY constraint failed"))
                    throw error;
                store.run("UPDATE tool_calls SET retention_stage=2,arguments_json='{}',created_at=0 WHERE id=?", c.id);
            }
        }
        store.run("UPDATE memory_privacy_maintenance SET active=0 WHERE id=1");
        const row = store.get("UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1 RETURNING privacy_epoch");
        return { epoch: Number(row.privacy_epoch), tasks: [...new Set(calls.map(call => String(call.task_id)))] };
    });
}
export const retrySafeTools = ["tool.search", "memory.search", "memory.read", "connector.list", "connector.tools", "device.inventory", "device.info", "device.list", "device.read", "skill.list", "skill.read"];
export const nodeRetentionSchema = keysSchema + `
  CREATE TABLE IF NOT EXISTS node_call_summaries(binding_id TEXT NOT NULL,call_id TEXT NOT NULL,
    capability TEXT NOT NULL,operation TEXT,status TEXT NOT NULL,received_at INTEGER NOT NULL,finished_at INTEGER NOT NULL,
    acknowledged_at INTEGER NOT NULL,PRIMARY KEY(binding_id,call_id)) WITHOUT ROWID;
  CREATE INDEX IF NOT EXISTS node_ack_age ON node_calls(result_acknowledged_at) WHERE result_acknowledged_at IS NOT NULL;
`;
export function pruneNodeCalls(db, at = Date.now()) {
    db.exec("BEGIN IMMEDIATE");
    try {
        const rows = db.prepare(`SELECT binding_id,call_id,capability,status,received_at,finished_at,result_acknowledged_at,
      CASE WHEN capability='device.computer' THEN json_extract(arguments_json,'$.operation') END AS operation
      FROM node_calls WHERE result_acknowledged_at<=? AND finished_at IS NOT NULL ORDER BY result_acknowledged_at LIMIT 64`).all(at - detailsAge);
        for (const r of rows) {
            db.prepare("INSERT OR IGNORE INTO retired_call_keys VALUES(?)").run(retentionKey("node", String(r.binding_id), String(r.call_id)));
            db.prepare("INSERT INTO node_call_summaries VALUES(?,?,?,?,?,?,?,?)")
                .run(r.binding_id, r.call_id, r.capability, r.operation, r.status, r.received_at, r.finished_at, r.result_acknowledged_at);
            db.prepare("DELETE FROM node_calls WHERE binding_id=? AND call_id=?").run(r.binding_id, r.call_id);
        }
        db.prepare("DELETE FROM node_call_summaries WHERE acknowledged_at<=?").run(at - summaryAge);
        db.exec("COMMIT");
    }
    catch (error) {
        db.exec("ROLLBACK");
        throw error;
    }
}
