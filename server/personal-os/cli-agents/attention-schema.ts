// Migration 98: per-session attention phase, last turn outcome and user seen timestamp (attention.ts).
export const cliAttentionSchema = `
CREATE TABLE IF NOT EXISTS cli_session_attention (
  session_key TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  phase TEXT CHECK (phase IS NULL OR phase IN ('error','needs_you','decide','done','working','dispatched','reviewing','idle')),
  phase_since INTEGER,
  turn_ended_at INTEGER,
  turn_device_ended_at INTEGER,
  turn_reason TEXT CHECK (turn_reason IS NULL OR turn_reason IN ('end','error','interrupted')),
  turn_error TEXT,
  turn_by_bot INTEGER NOT NULL DEFAULT 0 CHECK (turn_by_bot IN (0, 1)),
  seen_at INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX IF NOT EXISTS cli_session_attention_scope ON cli_session_attention(workspace_id, owner_user_id);
-- Who sent the turn that just ended is read from the latest send/steer op of the session.
CREATE INDEX IF NOT EXISTS cli_agent_ops_session ON cli_agent_ops(session_key, created_at);
`;
