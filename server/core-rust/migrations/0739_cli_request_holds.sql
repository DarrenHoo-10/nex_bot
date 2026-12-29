-- D23 decides ownership in the same transaction. This projection allows
-- D25 read paths to omit held cards without locking the workflow.
ALTER TABLE app.cli_agent_requests ADD COLUMN team_held boolean NOT NULL DEFAULT false;
