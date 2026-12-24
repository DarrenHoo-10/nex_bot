import { CoreStore, type Row } from './store.ts';
import type { HandoverJobReport } from './handover-format.ts';
import { publicModelFailure } from './model-errors.ts';

export const handoverSchema = `
CREATE TABLE IF NOT EXISTS conversation_handovers (
  conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),
  bot_id TEXT NOT NULL,
  first_entry TEXT NOT NULL,
  last_entry TEXT NOT NULL,
  started_at INTEGER NOT NULL,
  ended_at INTEGER NOT NULL,
  body TEXT NOT NULL,
  model TEXT NOT NULL,
  input_tokens INTEGER NOT NULL DEFAULT 0,
  output_tokens INTEGER NOT NULL DEFAULT 0,
  cache_read INTEGER NOT NULL DEFAULT 0,
  cache_write INTEGER NOT NULL DEFAULT 0,
  duration_ms INTEGER NOT NULL DEFAULT 0,
  notes_snapshot_json TEXT NOT NULL CHECK (json_valid(notes_snapshot_json)),
  gathered_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS conversation_handovers_bot ON conversation_handovers(bot_id);
CREATE INDEX IF NOT EXISTS context_checkpoints_conv ON context_checkpoints(conversation_id, created_at);
`;

export const maintenanceRunsV136Schema = `
CREATE TABLE maintenance_runs_v136(
  id TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL,
  bot_id TEXT NOT NULL,
  runtime_session_id TEXT NOT NULL,
  model_id TEXT NOT NULL,
  reason TEXT NOT NULL CHECK(reason IN ('digest','budget','prepare')),
  status TEXT NOT NULL CHECK(status IN ('active','ended','failed','interrupted')),
  estimate INTEGER NOT NULL,
  error TEXT,
  started_at INTEGER NOT NULL,
  ended_at INTEGER,
  CHECK((status='active')=(ended_at IS NULL))
) STRICT;
INSERT INTO maintenance_runs_v136 SELECT id,conversation_id,bot_id,runtime_session_id,model_id,reason,status,estimate,error,started_at,ended_at FROM maintenance_runs;
DROP TABLE maintenance_runs;
ALTER TABLE maintenance_runs_v136 RENAME TO maintenance_runs;
CREATE UNIQUE INDEX IF NOT EXISTS maintenance_one_active ON maintenance_runs(conversation_id) WHERE ended_at IS NULL;
CREATE INDEX IF NOT EXISTS maintenance_runs_conversation ON maintenance_runs(conversation_id,started_at);
`;

export interface PreparedHandoverRecord {
  conversationId: string;
  botId: string;
  firstEntry: string;
  lastEntry: string;
  startedAt: number;
  endedAt: number;
  body: string;
  model: string;
  inputTokens: number;
  outputTokens: number;
  cacheRead: number;
  cacheWrite: number;
  durationMs: number;
  notesSnapshot: Record<string, number>;
  /** Epoch ms when handover inputs (notes & job reports) were gathered before writing. */
  gatheredAt: number;
  createdAt: number;
}

function toRecord(row: Row): PreparedHandoverRecord {
  let notesSnapshot: Record<string, number> = {};
  try {
    const parsed = JSON.parse(String(row.notes_snapshot_json)) as Record<string, unknown>;
    for (const [key, value] of Object.entries(parsed)) {
      if (typeof value === 'number' && Number.isFinite(value)) notesSnapshot[key] = value;
    }
  } catch {
    notesSnapshot = {};
  }
  return {
    conversationId: String(row.conversation_id),
    botId: String(row.bot_id),
    firstEntry: String(row.first_entry),
    lastEntry: String(row.last_entry),
    startedAt: Number(row.started_at),
    endedAt: Number(row.ended_at),
    body: String(row.body),
    model: String(row.model),
    inputTokens: Number(row.input_tokens),
    outputTokens: Number(row.output_tokens),
    cacheRead: Number(row.cache_read),
    cacheWrite: Number(row.cache_write),
    durationMs: Number(row.duration_ms),
    notesSnapshot,
    gatheredAt: Number(row.gathered_at ?? row.created_at),
    createdAt: Number(row.created_at),
  };
}

export function getPreparedHandover(store: CoreStore, conversationId: string): PreparedHandoverRecord | undefined {
  const row = store.get('SELECT * FROM conversation_handovers WHERE conversation_id=?', conversationId);
  return row ? toRecord(row) : undefined;
}

export function savePreparedHandover(store: CoreStore, record: PreparedHandoverRecord): void {
  store.run(
    `INSERT INTO conversation_handovers(
      conversation_id, bot_id, first_entry, last_entry, started_at, ended_at,
      body, model, input_tokens, output_tokens, cache_read, cache_write,
      duration_ms, notes_snapshot_json, gathered_at, created_at
    ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
    ON CONFLICT(conversation_id) DO UPDATE SET
      bot_id=excluded.bot_id,
      first_entry=excluded.first_entry,
      last_entry=excluded.last_entry,
      started_at=excluded.started_at,
      ended_at=excluded.ended_at,
      body=excluded.body,
      model=excluded.model,
      input_tokens=excluded.input_tokens,
      output_tokens=excluded.output_tokens,
      cache_read=excluded.cache_read,
      cache_write=excluded.cache_write,
      duration_ms=excluded.duration_ms,
      notes_snapshot_json=excluded.notes_snapshot_json,
      gathered_at=excluded.gathered_at,
      created_at=excluded.created_at`,
    record.conversationId,
    record.botId,
    record.firstEntry,
    record.lastEntry,
    record.startedAt,
    record.endedAt,
    record.body,
    record.model,
    record.inputTokens,
    record.outputTokens,
    record.cacheRead,
    record.cacheWrite,
    record.durationMs,
    JSON.stringify(record.notesSnapshot),
    record.gatheredAt,
    record.createdAt,
  );
}

export function deleteHandoverForConversation(store: CoreStore, conversationId: string): void {
  store.run('DELETE FROM conversation_handovers WHERE conversation_id=?', conversationId);
}

export function deleteHandoversForBot(store: CoreStore, botId: string): void {
  store.run('DELETE FROM conversation_handovers WHERE bot_id=?', botId);
}

export function deleteHandoversForTask(store: CoreStore, taskId: string): void {
  store.run('DELETE FROM conversation_handovers WHERE conversation_id IN (SELECT conversation_id FROM tasks WHERE id=?)', taskId);
}

export function deleteHandoversForConversations(
  store: CoreStore,
  conversationsSubquery: string,
  ...params: Array<string | number | null>
): void {
  store.run(`DELETE FROM conversation_handovers WHERE conversation_id IN (${conversationsSubquery})`, ...params);
}

/** Timestamp of the most recent activated handover checkpoint for this conversation (0 if none). */
export function lastActivatedHandoverAt(store: CoreStore, conversationId: string): number {
  const row = store.get(
    'SELECT MAX(created_at) AS at FROM context_checkpoints WHERE conversation_id=?',
    conversationId,
  );
  return Number(row?.at ?? 0);
}

/**
 * Background job reports (summary + detail) that arrived in `(sinceAt, untilAt]` for this conversation.
 * Topic conversations see only jobs spawned from that topic; main chat sees non-topic jobs of the assistant.
 */
export function recentJobReportsForHandover(
  store: CoreStore,
  botId: string,
  conversationId: string,
  sinceAt: number,
  untilAt?: number,
): HandoverJobReport[] {
  const isTopic = Boolean(store.get('SELECT 1 FROM agent_topics WHERE conversation_id=?', conversationId));
  const upperClause = untilAt !== undefined ? ' AND r.created_at <= ?' : '';
  const params = untilAt !== undefined
    ? [isTopic ? conversationId : botId, sinceAt, untilAt]
    : [isTopic ? conversationId : botId, sinceAt];
  const rows = isTopic
    ? store.all(
        `SELECT r.job_id, r.state, r.summary, r.detail, r.message_id, r.created_at, j.title
         FROM agent_job_reports r
         JOIN agent_jobs j ON j.id = r.job_id
         JOIN agent_topic_children c ON c.conversation_id = j.conversation_id
         WHERE c.root_conversation_id = ?
           AND r.message_id IS NOT NULL
           AND r.created_at > ?${upperClause}
           AND NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id = r.task_id)
           AND NOT EXISTS (SELECT 1 FROM agent_messages m WHERE m.id = r.message_id AND (m.deleted_at IS NOT NULL OR m.content = '[已遗忘]'))
         ORDER BY r.created_at ASC, r.rowid ASC`,
        ...params,
      )
    : store.all(
        `SELECT r.job_id, r.state, r.summary, r.detail, r.message_id, r.created_at, j.title
         FROM agent_job_reports r
         JOIN agent_jobs j ON j.id = r.job_id
         WHERE j.bot_id = ?
           AND NOT EXISTS (SELECT 1 FROM agent_topic_children c WHERE c.conversation_id = j.conversation_id)
           AND r.message_id IS NOT NULL
           AND r.created_at > ?${upperClause}
           AND NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id = r.task_id)
           AND NOT EXISTS (SELECT 1 FROM agent_messages m WHERE m.id = r.message_id AND (m.deleted_at IS NOT NULL OR m.content = '[已遗忘]'))
         ORDER BY r.created_at ASC, r.rowid ASC`,
        ...params,
      );
  return rows.map((row) => {
    const state = String(row.state);
    const summary = state === 'failed' ? publicModelFailure(String(row.summary)) : String(row.summary);
    const detail = typeof row.detail === 'string' && row.detail.trim() ? row.detail.trim() : undefined;
    return {
      ref: `message:${row.message_id}`,
      jobId: String(row.job_id),
      title: String(row.title),
      state,
      reportedAt: Number(row.created_at),
      summary,
      ...(detail ? { detail } : {}),
    };
  });
}
