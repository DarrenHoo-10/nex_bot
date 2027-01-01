-- Store encrypted raw turn reply and question classification directly on
-- app.cli_session_attention so mobile attention, notifications, and Live
-- Activity share one source of truth even after cli_mobile_pending is drained.
-- Table protection, write guards, and state_event triggers already exist on
-- app.cli_session_attention (0730_cli_sessions.sql).
ALTER TABLE app.cli_session_attention
  ADD COLUMN IF NOT EXISTS asked boolean NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS reply text;

-- Partial indexes keep attention calculation O(active) in 5000-session workspaces.
CREATE INDEX IF NOT EXISTS cli_sessions_active
  ON app.cli_agent_sessions(wid, key)
  WHERE hidden = 0 AND state IN ('running', 'waiting');

CREATE INDEX IF NOT EXISTS cli_attention_unseen
  ON app.cli_session_attention(wid, session_key)
  WHERE turn_ended_at IS NOT NULL AND turn_ended_at > seen_at;
