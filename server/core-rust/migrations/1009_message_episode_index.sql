-- Index for episode visibility checks filtering app.message by
-- (wid, conversation_id, created_ms BETWEEN started_at AND ended_at).
CREATE INDEX IF NOT EXISTS memory_episode_messages
  ON app.message(wid, conversation_id, created_ms);
