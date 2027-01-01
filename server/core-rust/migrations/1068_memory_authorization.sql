-- A model edit changes version, but only an opt-out revokes prior grants.
-- Re-enabling cannot revive a request that crossed a revocation boundary.
ALTER TABLE app.workspace_memory_settings
  ADD COLUMN accept_from bigint NOT NULL DEFAULT 0,
  ADD COLUMN muse_from bigint NOT NULL DEFAULT 0,
  ADD COLUMN enabled_at bigint NOT NULL DEFAULT ((extract(epoch FROM statement_timestamp()) * 1000)::bigint);

-- Existing progress, including retries, survives all changes of provider.
-- New assistants start at the workspace activation boundary, not scan time.
ALTER TABLE app.workspace_memory_settings ALTER COLUMN enabled_at SET DEFAULT 0;
DROP INDEX app.memory_due;
ALTER TABLE app.assistant_memory_settings DROP COLUMN enabled;
CREATE INDEX memory_due ON app.assistant_memory_settings(wid,next_attempt,bot_id);

-- Only new create requests compete. Existing imports, edits and explicit
-- supersessions retain their identity and may legitimately share content.
ALTER TABLE app.workspace_memories ADD COLUMN dedup_create boolean NOT NULL DEFAULT false;
CREATE UNIQUE INDEX note_create_once ON app.workspace_memories
  (wid,workspace_id,owner_user_id,scope,project_key,bot_id,content_hash) NULLS NOT DISTINCT
  WHERE dedup_create AND version=1 AND status='active';
