// Migration 35: topic entries (docs/plans/memory-recall.md sections 4.5, 4.9 and 5).
//  - assistant_memories gains the kind 'topic' (a title and a body of at most 400 tokens). SQLite cannot alter a CHECK
//    constraint, so the table is rebuilt once, keeping every row and its rowid; the migration is a no-op when the
//    table already allows topics, so running it twice changes nothing. Retired rows use status 'retired'.
//  - assistant_topic_evidence: the atomic facts (and folded observations) a topic rests on. The topic row's own
//    refs_json is the union of their source references, so `valid()` still checks a topic against the originals and
//    forgetting a source reaches every topic that cites it.
//  - assistant_topics: what the core memory index says about a topic (one summary line) and what was last written there.
//  - assistant_topic_state: when the core memory was last patched from topics, and how many facts were merged since.
//  - assistant_memory_migrations: one row per assistant and one-time migration (marker, snapshot and progress).
export const TOPIC_MIGRATION = 35;

export const assistantMemoriesTable = (name: string) => `CREATE TABLE ${name}(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),kind TEXT NOT NULL CHECK(kind IN ('fact','experience','observation','understanding','topic')),title TEXT NOT NULL,content TEXT NOT NULL,refs_json TEXT NOT NULL,version INTEGER NOT NULL DEFAULT 1,status TEXT NOT NULL DEFAULT 'active',created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL) STRICT;`;

/** The statements that rebuild assistant_memories with the topic kind (run only when it does not allow it yet). */
export const rebuildMemories = `
${assistantMemoriesTable('assistant_memories_v35')}
INSERT INTO assistant_memories_v35(rowid,id,bot_id,kind,title,content,refs_json,version,status,created_at,updated_at) SELECT rowid,id,bot_id,kind,title,content,refs_json,version,status,created_at,updated_at FROM assistant_memories ORDER BY rowid;
DROP TABLE assistant_memories;
ALTER TABLE assistant_memories_v35 RENAME TO assistant_memories;
CREATE INDEX assistant_memories_bank ON assistant_memories(bot_id,status,kind);
`;

/**
 * Migration 81 (memory v2, docs/plans/memory-v2.md): who said a fact (user | assistant | tool), what it is about
 * (user | world | assistant), and whether it is restricted (health, financial accounts, documents and credentials,
 * family). Rows written before keep NULL classes and are read as their kind always was; their sensitivity is 'normal'.
 */
export const memoryClassSchema = `
ALTER TABLE assistant_memories ADD COLUMN asserted_by TEXT;
ALTER TABLE assistant_memories ADD COLUMN about TEXT;
ALTER TABLE assistant_memories ADD COLUMN sensitivity TEXT NOT NULL DEFAULT 'normal';
ALTER TABLE assistant_topics ADD COLUMN sensitivity TEXT NOT NULL DEFAULT 'normal';
`;

/**
 * Migration 82 (memory v2, step 2): the one-time cleanup of what existed before. Per assistant, `classes-v1` re-reads the
 * facts and experiences written before migration 81 under the new classes, then `dedupe-v1` merges the topics that were the
 * same subject (split by the old classes, or made twice). Only rows that exist now are their work (`snapshot_rowid`); a new
 * installation starts with nothing to clean. `topic_pairs_judged` keeps the pairs the model found to be different subjects.
 */
export const memoryCleanupSchema = `
CREATE TABLE IF NOT EXISTS topic_pairs_judged(a TEXT NOT NULL,b TEXT NOT NULL,verdict TEXT NOT NULL,judged_at INTEGER NOT NULL,PRIMARY KEY(a,b)) STRICT;
INSERT OR IGNORE INTO assistant_memory_migrations(bot_id,name,state,snapshot_rowid,started_at)
  SELECT m.bot_id,'classes-v1','running',MAX(m.rowid),CAST(unixepoch('subsec')*1000 AS INTEGER) FROM assistant_memories m JOIN bots b ON b.id=m.bot_id
  WHERE m.kind IN ('fact','experience') AND m.status='active' AND m.asserted_by IS NULL AND b.status='active' GROUP BY m.bot_id;
INSERT OR IGNORE INTO assistant_memory_migrations(bot_id,name,state,snapshot_rowid,started_at)
  SELECT m.bot_id,'dedupe-v1','running',MAX(m.rowid),CAST(unixepoch('subsec')*1000 AS INTEGER) FROM assistant_memories m JOIN bots b ON b.id=m.bot_id
  WHERE m.kind='topic' AND m.status='active' AND b.status='active' GROUP BY m.bot_id;
`;

/** Migration 83 (memory v2, step 3): the memory health alerts raised as todos, and when each cleared (memory-health.ts). */
export const memoryAlertSchema = `
CREATE TABLE IF NOT EXISTS memory_alerts(key TEXT PRIMARY KEY,todo_id TEXT,raised_at INTEGER NOT NULL,cleared_at INTEGER) STRICT;
`;

/** Migration 84 (memory v2, decision 3): how far the NexAgent turns have been read for the user's decisions (nexagent-memory.ts). */
export const nexagentMemorySchema = `
CREATE TABLE IF NOT EXISTS cli_memory_state(id INTEGER PRIMARY KEY CHECK(id=1),covered_until INTEGER NOT NULL DEFAULT 0,covered_turn TEXT NOT NULL DEFAULT '',failures INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0) STRICT;
`;

// Queued transfers alone are normal even without a client. An attempted write,
// a persisted result or an unfinished remote deletion needs reconciliation before
// we can drop its identifiers and mark a local forget operation complete.
export const adapterActivitySql = `
SELECT 1 WHERE EXISTS (SELECT 1 FROM memory_transfers WHERE attempts>0 OR status NOT IN ('queued','cancelled'))
  OR EXISTS (SELECT 1 FROM memory_transfer_receipts)
  OR EXISTS (SELECT 1 FROM memory_bank_bindings WHERE content_generation>0)
  OR EXISTS (SELECT 1 FROM memory_bank_retirements WHERE status IN ('running','unknown'))
  OR EXISTS (SELECT 1 FROM memory_bank_retirements WHERE status='queued'
    AND (EXISTS (SELECT 1 FROM secrets WHERE id='memory-plugin-settings')
      OR EXISTS (SELECT 1 FROM bot_lifecycle_banks)))
  OR EXISTS (SELECT 1 FROM memory_model_invocations)
  OR EXISTS (SELECT 1 FROM memory_syntheses)
  OR EXISTS (SELECT 1 FROM memory_publications)
`;

/** Migration 85 (memory v2, decision 5). Keep task provenance for keyword
 * forgetting in Core, then remove the unused adapter's tables children first. */
export const dropAdapterSchema = `
INSERT OR IGNORE INTO assistant_memory_uses(task_id,message_id)
  SELECT u.task_id, CASE WHEN s.source_kind='document' THEN 'document:'||s.original_id ELSE s.original_id END
  FROM memory_task_sources u JOIN memory_source_registry s ON s.id=u.source_id;
DROP TABLE IF EXISTS memory_publications;
DROP TABLE IF EXISTS memory_source_edges;
DROP TABLE IF EXISTS memory_task_sources;
DROP TABLE IF EXISTS memory_provider_documents;
DROP TABLE IF EXISTS memory_transfer_receipts;
DROP TABLE IF EXISTS memory_transfers;
DROP TABLE IF EXISTS memory_bank_retirements;
DROP TABLE IF EXISTS memory_model_invocations;
DROP TABLE IF EXISTS memory_syntheses;
DROP TABLE IF EXISTS memory_tombstones;
DROP TABLE IF EXISTS bot_lifecycle_banks;
DROP TABLE IF EXISTS memory_source_registry;
DROP TABLE IF EXISTS memory_bank_bindings;
UPDATE memory_forget_rules SET status='completed',completed_at=COALESCE(completed_at,CAST(strftime('%s','now') AS INTEGER)*1000) WHERE status='cleaning';
DELETE FROM secrets WHERE id IN ('memory-plugin-settings','memory-plugin-origin','memory-pg-key');
`;

/**
 * Migration 86: the backup memory model, one of the default connection's models ('' = none). A memory or tidy-up call
 * whose primary model fails is sent once more to it (assistant-model.ts). 85 is taken by the Hindsight adapter removal.
 */
export const memoryFallbackSchema = `
ALTER TABLE workspace_memory_settings ADD COLUMN fallback_model TEXT NOT NULL DEFAULT '';
`;

export const topicSchema = `
CREATE INDEX IF NOT EXISTS assistant_memories_bank ON assistant_memories(bot_id,status,kind);
CREATE TABLE IF NOT EXISTS assistant_topic_evidence(topic_id TEXT NOT NULL,memory_id TEXT NOT NULL,added_at INTEGER NOT NULL,PRIMARY KEY(topic_id,memory_id)) STRICT;
CREATE INDEX IF NOT EXISTS assistant_topic_evidence_memory ON assistant_topic_evidence(memory_id);
CREATE TABLE IF NOT EXISTS assistant_topics(topic_id TEXT PRIMARY KEY,bot_id TEXT NOT NULL,summary TEXT NOT NULL,indexed_title TEXT,indexed_summary TEXT,indexed_at INTEGER) STRICT;
CREATE TABLE IF NOT EXISTS assistant_topic_state(bot_id TEXT PRIMARY KEY,core_patched_at INTEGER NOT NULL DEFAULT 0,facts_since_patch INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE IF NOT EXISTS assistant_memory_migrations(bot_id TEXT NOT NULL,name TEXT NOT NULL,state TEXT NOT NULL CHECK(state IN ('running','done')),snapshot_rowid INTEGER NOT NULL,triaged_rowid INTEGER NOT NULL DEFAULT 0,retired INTEGER NOT NULL DEFAULT 0,started_at INTEGER NOT NULL,completed_at INTEGER,PRIMARY KEY(bot_id,name)) STRICT;
DELETE FROM assistant_memory_steps WHERE step='understanding';
`;
