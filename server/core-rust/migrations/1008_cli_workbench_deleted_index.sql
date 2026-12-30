-- Partial index for deleted CLI workbench rows consulted by cli_directory's
-- anti-join on every cli.sessions sync.
CREATE INDEX IF NOT EXISTS cli_workbench_deleted
  ON app.cli_agent_workbench(wid, id, session_key)
  WHERE deleted_at IS NOT NULL;
