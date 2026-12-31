-- Partial order-aligned indexes for latest persisted CLI session permissions
-- and effort lookups from app.cli_agent_ops. Leading keys (wid, device_id,
-- session_key) preserve workspace/device scope and let session-scoped
-- LATERAL/LIMIT 1 lookups avoid workspace-wide DISTINCT ON scans and repeated
-- args_json parsing across unrelated ops.

CREATE INDEX IF NOT EXISTS cli_agent_ops_session_permissions
  ON app.cli_agent_ops (
    wid,
    device_id,
    session_key,
    coalesce(finished_at, created_at) DESC,
    legacy_seq DESC
  )
  WHERE status = 'succeeded'
    AND session_key IS NOT NULL
    AND op IN ('start', 'continue');

-- A key may contain JSON Unicode escapes. False positives are filtered by
-- the reader. No cast of historical TEXT is required during migration.
CREATE INDEX IF NOT EXISTS cli_agent_ops_session_effort
  ON app.cli_agent_ops (
    wid,
    device_id,
    session_key,
    coalesce(finished_at, created_at) DESC,
    legacy_seq DESC
  )
  WHERE status = 'succeeded'
    AND session_key IS NOT NULL
    AND op IN ('start', 'continue', 'send')
    AND (strpos(args_json, '"effort"')>0 OR strpos(args_json,chr(92)||'u')>0);
