-- Only a new input changes the current round. This optimistic token is
-- separate from the archive version exposed to clients.
ALTER TABLE app.agent_jobs ADD COLUMN admission_revision bigint NOT NULL DEFAULT 0;
