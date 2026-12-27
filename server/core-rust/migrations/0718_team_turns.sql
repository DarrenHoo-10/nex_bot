-- Recovery belongs to the exact dispatch, never to a recycled session key.
ALTER TABLE app.cli_team_dispatches ADD COLUMN pending_end_turn bigint,
 ADD COLUMN pending_end_at bigint, ADD COLUMN nudge_due bigint;
