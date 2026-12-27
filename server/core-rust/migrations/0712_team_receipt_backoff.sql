-- Only reconcile unknown effects. Stop polling after eight reads, then
-- accept a targeted receipt notification without re-enqueuing the command.
ALTER TABLE app.cli_team_effects ADD COLUMN lookup_attempts smallint NOT NULL DEFAULT 0
 CHECK (lookup_attempts BETWEEN 0 AND 8);
