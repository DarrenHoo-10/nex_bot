-- Keep the last root through device announcements that omit a repository.
ALTER TABLE app.cli_agent_sessions ADD COLUMN repo_root text;
CREATE INDEX cli_session_repo ON app.cli_agent_sessions(wid,device_id,hashtextextended(cwd,0),last_activity_at DESC,key)
 WHERE repo_root IS NOT NULL;
CREATE INDEX cli_managed_start ON app.cli_agent_ops(wid,device_id,session_key)
 WHERE status='succeeded' AND op IN ('start','continue');
CREATE INDEX cli_session_permissions ON app.cli_agent_requests(wid,created_at,id)
 WHERE status='pending' AND tool IN ('nexbot:secret:confirm','nexbot:memory:confirm','nexbot:kb:confirm');
