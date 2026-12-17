// Migration 98: which Agent looks after which project directories and Agent sessions, and the work an Agent
// handed to a session (bot-links.ts). The main Agent is a row in agent_roles (role='main'), not a column here.
export const botLinkSchema = `
CREATE TABLE IF NOT EXISTS bot_projects (
  id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  bot_id TEXT NOT NULL REFERENCES bots(id),
  device_id TEXT NOT NULL,
  cwd TEXT NOT NULL,
  label TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  UNIQUE (workspace_id, owner_user_id, device_id, cwd)
) STRICT;
CREATE INDEX IF NOT EXISTS bot_projects_bot ON bot_projects(bot_id);
CREATE TABLE IF NOT EXISTS bot_cli_sessions (
  session_key TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  bot_id TEXT NOT NULL REFERENCES bots(id),
  origin TEXT NOT NULL CHECK (origin IN ('started','linked','assigned')),
  created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS bot_cli_sessions_bot ON bot_cli_sessions(bot_id);
CREATE TABLE IF NOT EXISTS bot_cli_dispatches (
  id TEXT PRIMARY KEY,
  bot_id TEXT NOT NULL REFERENCES bots(id),
  session_key TEXT NOT NULL,
  conversation_id TEXT,
  session_id TEXT,
  title TEXT NOT NULL,
  done_when_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(done_when_json)),
  status TEXT NOT NULL CHECK (status IN ('running','reviewing','accepted','needs_user','cancelled')),
  rework_count INTEGER NOT NULL DEFAULT 0 CHECK (rework_count BETWEEN 0 AND 2),
  after_turn INTEGER NOT NULL DEFAULT 0,
  base_turn INTEGER,
  base_ended_at INTEGER,
  prompt_hash TEXT,
  sent_at INTEGER NOT NULL,
  result_turn INTEGER,
  result_reason TEXT,
  result_error TEXT,
  result_text TEXT,
  question TEXT,
  delivered_at INTEGER,
  delivery_task_id TEXT,
  delivery_attempts INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS bot_cli_dispatches_active ON bot_cli_dispatches(session_key) WHERE status IN ('running','reviewing');
CREATE INDEX IF NOT EXISTS bot_cli_dispatches_bot ON bot_cli_dispatches(bot_id,status);
CREATE INDEX IF NOT EXISTS bot_cli_dispatches_session ON bot_cli_dispatches(session_key,created_at);
`;

// Migration 101. NULL means the dispatch predates explicit links. A new dispatch
// starts with [], so even a live run inherited from the same session is unrelated.
// Bind at insertion, atomically with the run, before any team events can fire.
export const dispatchChecksSchema = `
ALTER TABLE bot_cli_dispatches ADD COLUMN checks_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(checks_json));
ALTER TABLE bot_cli_dispatches ADD COLUMN team_runs_json TEXT CHECK (team_runs_json IS NULL OR json_valid(team_runs_json));
CREATE TRIGGER IF NOT EXISTS bot_dispatch_team_run AFTER INSERT ON cli_team_runs
BEGIN
  UPDATE bot_cli_dispatches
     SET team_runs_json=json_insert(COALESCE(team_runs_json,'[]'), '$[#]', json_object('id', NEW.id, 'round', rework_count))
   WHERE session_key=NEW.lead_key AND status='running';
END;
`;
