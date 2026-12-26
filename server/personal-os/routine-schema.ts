export const routineSchema = `
ALTER TABLE agent_routines ADD COLUMN task_kind TEXT NOT NULL DEFAULT 'action' CHECK(task_kind IN ('reminder','monitor','report','action'));
ALTER TABLE agent_routines ADD COLUMN run_at INTEGER;
UPDATE agent_routines SET task_kind=CASE schedule_kind WHEN 'once' THEN 'reminder' WHEN 'interval' THEN 'monitor' ELSE 'report' END;
UPDATE agent_routines SET run_at=COALESCE(next_due_at,(SELECT MAX(scheduled_at) FROM routine_occurrences WHERE routine_id=agent_routines.id)) WHERE schedule_kind='once';
UPDATE agent_routines SET interval_ms=300000,version=version+1 WHERE schedule_kind='interval' AND interval_ms<300000;
CREATE TABLE routine_occurrences_v2 (
 id TEXT PRIMARY KEY, routine_id TEXT NOT NULL REFERENCES agent_routines(id), routine_version INTEGER NOT NULL,
 scheduled_at INTEGER NOT NULL, status TEXT NOT NULL CHECK(status IN ('pending','running','succeeded','failed','cancelled','skipped')),
 task_id TEXT UNIQUE REFERENCES tasks(id), created_at INTEGER NOT NULL,
 name TEXT NOT NULL, prompt TEXT NOT NULL, task_kind TEXT NOT NULL,
 trigger_source TEXT NOT NULL CHECK(trigger_source IN ('schedule','manual')), expires_at INTEGER,
 reason TEXT, started_at INTEGER, finished_at INTEGER,
 UNIQUE(routine_id,scheduled_at), CHECK((status='running') <= (task_id IS NOT NULL))
) STRICT;
INSERT INTO routine_occurrences_v2
 SELECT o.id,o.routine_id,o.routine_version,o.scheduled_at,o.status,o.task_id,o.created_at,
 r.name,r.prompt,r.task_kind,CASE WHEN o.id LIKE 'manual:%' THEN 'manual' ELSE 'schedule' END,
 CASE WHEN o.id LIKE 'manual:%' THEN NULL ELSE o.scheduled_at + CASE r.task_kind WHEN 'reminder' THEN 300000 WHEN 'monitor' THEN MIN(COALESCE(r.interval_ms,900000),900000) WHEN 'report' THEN 43200000 ELSE 1800000 END END,
 NULL,t.created_at,t.ended_at
 FROM routine_occurrences o JOIN agent_routines r ON r.id=o.routine_id LEFT JOIN tasks t ON t.id=o.task_id;
DROP TABLE routine_occurrences;
ALTER TABLE routine_occurrences_v2 RENAME TO routine_occurrences;
CREATE INDEX routine_pending ON routine_occurrences(status,scheduled_at);
UPDATE routine_occurrences SET status='skipped',reason='已合并到最新一次执行',finished_at=created_at
 WHERE status='pending' AND trigger_source='schedule' AND EXISTS(
 SELECT 1 FROM routine_occurrences newer WHERE newer.routine_id=routine_occurrences.routine_id
 AND newer.status='pending' AND newer.trigger_source='schedule' AND newer.scheduled_at>routine_occurrences.scheduled_at);
`;

export const routineRetrySchema = `
DROP TABLE IF EXISTS routine_occurrences_v3;
CREATE TABLE routine_occurrences_v3 (
 id TEXT PRIMARY KEY,
 routine_id TEXT NOT NULL REFERENCES agent_routines(id),
 routine_version INTEGER NOT NULL,
 scheduled_at INTEGER NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('pending','running','retrying','succeeded','failed','cancelled','skipped')),
 task_id TEXT UNIQUE REFERENCES tasks(id),
 created_at INTEGER NOT NULL,
 name TEXT NOT NULL,
 prompt TEXT NOT NULL,
 task_kind TEXT NOT NULL,
 trigger_source TEXT NOT NULL CHECK(trigger_source IN ('schedule','manual')),
 expires_at INTEGER,
 reason TEXT,
 started_at INTEGER,
 finished_at INTEGER,
 attempt INTEGER NOT NULL DEFAULT 0 CHECK(attempt>=0),
 max_attempts INTEGER NOT NULL DEFAULT 5 CHECK(max_attempts>=1),
 retry_at INTEGER,
 UNIQUE(routine_id,scheduled_at),
 CHECK((status='running') <= (task_id IS NOT NULL)),
 CHECK((status='retrying') <= (retry_at IS NOT NULL))
) STRICT;
INSERT INTO routine_occurrences_v3
 SELECT id,routine_id,routine_version,scheduled_at,status,task_id,created_at,
 name,prompt,task_kind,trigger_source,expires_at,reason,started_at,finished_at,
 CASE WHEN task_id IS NOT NULL THEN 1 ELSE 0 END, 5, NULL
 FROM routine_occurrences;
DROP TABLE routine_occurrences;
ALTER TABLE routine_occurrences_v3 RENAME TO routine_occurrences;
CREATE INDEX routine_pending ON routine_occurrences(status,scheduled_at);
CREATE INDEX routine_retrying ON routine_occurrences(retry_at) WHERE status='retrying';
CREATE INDEX lifecycle_routine_occurrences ON routine_occurrences(routine_id);
CREATE TRIGGER IF NOT EXISTS sync_routine_occurrences_INSERT AFTER INSERT ON routine_occurrences BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER IF NOT EXISTS sync_routine_occurrences_UPDATE AFTER UPDATE ON routine_occurrences BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER IF NOT EXISTS sync_routine_occurrences_DELETE AFTER DELETE ON routine_occurrences BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TABLE IF NOT EXISTS routine_occurrence_attempts (
 occurrence_id TEXT NOT NULL REFERENCES routine_occurrences(id) ON DELETE CASCADE,
 attempt INTEGER NOT NULL CHECK(attempt>=1),
 task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id),
 status TEXT NOT NULL CHECK(status IN ('running','succeeded','failed','cancelled','skipped')),
 error TEXT,
 started_at INTEGER NOT NULL,
 finished_at INTEGER,
 PRIMARY KEY(occurrence_id,attempt)
) STRICT;
CREATE INDEX IF NOT EXISTS routine_occurrence_attempts_task ON routine_occurrence_attempts(task_id);
INSERT OR IGNORE INTO routine_occurrence_attempts(occurrence_id,attempt,task_id,status,error,started_at,finished_at)
 SELECT o.id, 1, o.task_id,
 CASE WHEN o.status IN ('running','succeeded','failed','cancelled','skipped') THEN o.status ELSE 'failed' END,
 CASE WHEN o.status='failed' THEN COALESCE(o.reason, t.result_summary) ELSE NULL END,
 COALESCE(o.started_at, t.created_at, o.created_at),
 COALESCE(o.finished_at, t.ended_at)
 FROM routine_occurrences o
 LEFT JOIN tasks t ON t.id=o.task_id
 WHERE o.task_id IS NOT NULL;
`;
